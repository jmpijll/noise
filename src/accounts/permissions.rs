//! Scoped role & permission model (rc.4 B1).
//!
//! Resolution order for a server (non-DM) channel:
//! 1. the built-in `everyone` role's base permission set;
//! 2. the union of the member's assigned roles;
//! 3. section overrides (`everyone`, then member's roles union, then member);
//! 4. channel overrides (`everyone`, then member's roles union, then member);
//! 5. `administrator` and the server owner win over everything.
//!
//! Direct messages (`dm_channels`) are never accessible to third parties,
//! including the owner or administrators.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use super::{Denied, active, deny};

pub const PERM_VIEW_CHANNELS: u64 = 1 << 0;
pub const PERM_SEND_MESSAGES: u64 = 1 << 1;
pub const PERM_CONNECT_VOICE: u64 = 1 << 2;
pub const PERM_SPEAK: u64 = 1 << 3;
pub const PERM_STREAM: u64 = 1 << 4;
pub const PERM_MANAGE_MESSAGES: u64 = 1 << 5;
pub const PERM_MANAGE_CHANNELS: u64 = 1 << 6;
pub const PERM_MANAGE_ROLES: u64 = 1 << 7;
pub const PERM_MANAGE_INVITES: u64 = 1 << 8;
pub const PERM_KICK_MEMBERS: u64 = 1 << 9;
pub const PERM_BAN_MEMBERS: u64 = 1 << 10;
pub const PERM_MOVE_MEMBERS: u64 = 1 << 11;
pub const PERM_MUTE_MEMBERS: u64 = 1 << 12;
pub const PERM_MANAGE_EXPRESSIONS: u64 = 1 << 13;
pub const PERM_MANAGE_SERVER: u64 = 1 << 14;
pub const PERM_ADMINISTRATOR: u64 = 1 << 15;
pub const PERM_CREATE_INVITES: u64 = 1 << 16;
pub const PERM_CREATE_EXPRESSIONS: u64 = 1 << 17;

pub const ALL_PERMISSIONS: u64 = (1 << 18) - 1;

pub const CHANNEL_SCOPED_MASK: u64 = PERM_VIEW_CHANNELS
    | PERM_SEND_MESSAGES
    | PERM_CONNECT_VOICE
    | PERM_SPEAK
    | PERM_STREAM
    | PERM_MANAGE_MESSAGES;

pub const DEFAULT_EVERYONE_PERMISSIONS: u64 = PERM_VIEW_CHANNELS
    | PERM_SEND_MESSAGES
    | PERM_CONNECT_VOICE
    | PERM_SPEAK
    | PERM_STREAM
    | PERM_CREATE_INVITES
    | PERM_CREATE_EXPRESSIONS;

pub const DEFAULT_MODERATOR_PERMISSIONS: u64 = PERM_MANAGE_MESSAGES
    | PERM_MANAGE_INVITES
    | PERM_KICK_MEMBERS
    | PERM_BAN_MEMBERS
    | PERM_MOVE_MEMBERS
    | PERM_MUTE_MEMBERS
    | PERM_MANAGE_EXPRESSIONS;

pub const ALL_PERMISSION_SPECS: &[(&str, u64)] = &[
    ("view_channels", PERM_VIEW_CHANNELS),
    ("send_messages", PERM_SEND_MESSAGES),
    ("connect_voice", PERM_CONNECT_VOICE),
    ("speak", PERM_SPEAK),
    ("stream", PERM_STREAM),
    ("manage_messages", PERM_MANAGE_MESSAGES),
    ("manage_channels", PERM_MANAGE_CHANNELS),
    ("manage_roles", PERM_MANAGE_ROLES),
    ("create_invites", PERM_CREATE_INVITES),
    ("manage_invites", PERM_MANAGE_INVITES),
    ("kick_members", PERM_KICK_MEMBERS),
    ("ban_members", PERM_BAN_MEMBERS),
    ("move_members", PERM_MOVE_MEMBERS),
    ("mute_members", PERM_MUTE_MEMBERS),
    ("create_expressions", PERM_CREATE_EXPRESSIONS),
    ("manage_expressions", PERM_MANAGE_EXPRESSIONS),
    ("manage_server", PERM_MANAGE_SERVER),
    ("administrator", PERM_ADMINISTRATOR),
];

pub fn permission_bit(name: &str) -> Option<u64> {
    ALL_PERMISSION_SPECS
        .iter()
        .find_map(|&(spec, bit)| (spec == name).then_some(bit))
}

pub fn parse_permissions(names: &[String], allowed_mask: u64, field: &'static str) -> Result<u64> {
    let mut bits = 0u64;
    for name in names {
        let Some(bit) = permission_bit(name.as_str()) else {
            return deny(Denied::InvalidInput(field));
        };
        if (bit & allowed_mask) == 0 {
            return deny(Denied::InvalidInput(field));
        }
        bits |= bit;
    }
    Ok(bits)
}

pub fn format_permissions(bits: u64) -> Vec<&'static str> {
    ALL_PERMISSION_SPECS
        .iter()
        .filter_map(|&(name, bit)| ((bits & bit) != 0).then_some(name))
        .collect()
}

/// Validates a role colour (`#RRGGBB`, normalized lowercase). Empty clears it.
pub fn clean_color(color: &str) -> Result<Option<String>> {
    let trimmed = color.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() != 7
        || !trimmed.starts_with('#')
        || !trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return deny(Denied::InvalidInput("color"));
    }
    Ok(Some(trimmed.to_ascii_lowercase()))
}

pub fn everyone_role_id(db: &Connection) -> Result<i64> {
    Ok(db
        .prepare_cached("SELECT id FROM roles WHERE is_everyone = 1")?
        .query_row([], |r| r.get(0))?)
}

pub fn moderator_role_id(db: &Connection) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached("SELECT id FROM roles WHERE builtin = 'moderator'")?
        .query_row([], |r| r.get(0))
        .optional()?)
}

pub fn is_owner(db: &Connection, member: i64) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT rank = 'owner' FROM members WHERE id = ?1 AND removed_at IS NULL")?
        .query_row([member], |r| r.get(0))
        .optional()?
        .unwrap_or(false))
}

/// Highest role position for hierarchy checks (`i64::MAX` for the server owner).
pub fn highest_role_position(db: &Connection, member: i64) -> Result<i64> {
    if is_owner(db, member)? {
        return Ok(i64::MAX);
    }
    highest_assigned_role_position(db, member)
}

/// Highest assigned role position (0 when the member only has `everyone`).
/// Safe for JSON serialization (never returns `i64::MAX`).
pub fn highest_assigned_role_position(db: &Connection, member: i64) -> Result<i64> {
    let pos: i64 = db
        .prepare_cached(
            "SELECT COALESCE(MAX(r.position), 0)
             FROM member_roles mr
             JOIN roles r ON r.id = mr.role_id
             WHERE mr.member_id = ?1",
        )?
        .query_row([member], |r| r.get(0))?;
    Ok(pos)
}

/// Whether `actor` may perform a hierarchical moderation / role action on `target`.
/// Nobody may act on the owner. The owner may act on any active non-owner.
/// Non-owners may only act on active non-owners whose highest role is strictly below theirs.
pub fn can_act_on(db: &Connection, actor: i64, target: i64) -> Result<bool> {
    if !active(db, actor)? || !active(db, target)? {
        return Ok(false);
    }
    if is_owner(db, target)? {
        return Ok(false);
    }
    if is_owner(db, actor)? {
        return Ok(actor != target);
    }
    if actor == target {
        return Ok(false);
    }
    let actor_pos = highest_assigned_role_position(db, actor)?;
    let target_pos = highest_assigned_role_position(db, target)?;
    Ok(actor_pos > target_pos)
}

/// Whether `actor` may edit/assign/delete a role at `role_position`.
/// The owner may manage any role; non-owners may only manage roles strictly below their highest role.
pub fn can_manage_role_position(db: &Connection, actor: i64, role_position: i64) -> Result<bool> {
    if !active(db, actor)? {
        return Ok(false);
    }
    if is_owner(db, actor)? {
        return Ok(true);
    }
    let actor_pos = highest_assigned_role_position(db, actor)?;
    Ok(actor_pos > role_position)
}

struct MemberBase {
    active: bool,
    owner: bool,
    everyone_id: i64,
    /// Assigned roles (a handful; a `Vec` beats a set at this size).
    role_ids: Vec<i64>,
    base_perms: u64,
}

impl MemberBase {
    const INACTIVE: Self = Self {
        active: false,
        owner: false,
        everyone_id: 0,
        role_ids: Vec::new(),
        base_perms: 0,
    };

    fn add_role(&mut self, role: i64, perms: i64) {
        if !self.role_ids.contains(&role) {
            self.role_ids.push(role);
        }
        self.base_perms |= (perms as u64) & ALL_PERMISSIONS;
    }

    /// Owner and `administrator` hold every permission.
    fn finish(&mut self) {
        if self.owner || (self.base_perms & PERM_ADMINISTRATOR) != 0 {
            self.base_perms = ALL_PERMISSIONS;
        }
    }

    fn is_super(&self) -> bool {
        self.owner || (self.base_perms & PERM_ADMINISTRATOR) != 0
    }
}

/// The member, the `everyone` role and the member's roles in one statement.
const MEMBER_BASE_SQL: &str = "SELECT m.rank = 'owner', e.id, e.permissions, r.id, r.permissions
     FROM members m
     JOIN roles e ON e.is_everyone = 1
     LEFT JOIN member_roles mr ON mr.member_id = m.id
     LEFT JOIN roles r ON r.id = mr.role_id
     WHERE m.id = ?1 AND m.removed_at IS NULL";

fn load_member_base(db: &Connection, member: i64) -> Result<MemberBase> {
    let mut stmt = db.prepare_cached(MEMBER_BASE_SQL)?;
    let mut rows = stmt.query([member])?;
    let mut base = MemberBase::INACTIVE;
    while let Some(row) = rows.next()? {
        if !base.active {
            base.active = true;
            base.owner = row.get(0)?;
            base.everyone_id = row.get(1)?;
            base.base_perms = (row.get::<_, i64>(2)? as u64) & ALL_PERMISSIONS;
        }
        if let Some(role) = row.get::<_, Option<i64>>(3)? {
            base.add_role(role, row.get(4)?);
        }
    }
    base.finish();
    Ok(base)
}

/// Who an override row targets (`channel_overrides` / `section_overrides`
/// `target_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Role,
    Member,
}

#[derive(Clone, Copy, Debug)]
struct Override {
    kind: TargetKind,
    id: i64,
    allow: u64,
    deny: u64,
}

type Overrides = Vec<Override>;

/// The override at columns `at..at + 4` (`target_type, target_id, allow_bits,
/// deny_bits`); `None` for a target type resolution ignores.
fn read_override(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Option<Override>> {
    let kind = match row.get_ref(at)?.as_str().ok() {
        Some("role") => TargetKind::Role,
        Some("member") => TargetKind::Member,
        _ => return Ok(None),
    };
    Ok(Some(Override {
        kind,
        id: row.get(at + 1)?,
        allow: row.get::<_, i64>(at + 2)? as u64,
        deny: row.get::<_, i64>(at + 3)? as u64,
    }))
}

fn apply_override_layer(
    perms: &mut u64,
    everyone_id: i64,
    role_ids: &[i64],
    member_id: i64,
    overrides: &[Override],
) {
    // 1. everyone override
    for o in overrides {
        if o.kind == TargetKind::Role && o.id == everyone_id {
            *perms = (*perms & !(o.deny & CHANNEL_SCOPED_MASK)) | (o.allow & CHANNEL_SCOPED_MASK);
        }
    }
    // 2. member's roles union (allow beats deny within the roles tier)
    let mut role_allow = 0u64;
    let mut role_deny = 0u64;
    for o in overrides {
        if o.kind == TargetKind::Role && o.id != everyone_id && role_ids.contains(&o.id) {
            role_allow |= o.allow & CHANNEL_SCOPED_MASK;
            role_deny |= o.deny & CHANNEL_SCOPED_MASK;
        }
    }
    if role_deny != 0 || role_allow != 0 {
        *perms = (*perms & !role_deny) | role_allow;
    }
    // 3. member-specific override
    for o in overrides {
        if o.kind == TargetKind::Member && o.id == member_id {
            *perms = (*perms & !(o.deny & CHANNEL_SCOPED_MASK)) | (o.allow & CHANNEL_SCOPED_MASK);
        }
    }
}

fn finalize_channel_perms(mut perms: u64) -> u64 {
    if (perms & PERM_VIEW_CHANNELS) == 0 {
        return 0;
    }
    if (perms & PERM_CONNECT_VOICE) == 0 {
        perms &= !(PERM_SPEAK | PERM_STREAM);
    }
    perms & CHANNEL_SCOPED_MASK
}

/// Steps 3-5 for a non-DM channel: section then channel overrides, with
/// owner/administrator winning over everything.
fn server_channel_perms(
    member: i64,
    base: &MemberBase,
    everyone_id: i64,
    section_ov: &[Override],
    channel_ov: &[Override],
) -> u64 {
    if base.is_super() {
        return CHANNEL_SCOPED_MASK;
    }
    let mut perms = base.base_perms & CHANNEL_SCOPED_MASK;
    if !section_ov.is_empty() {
        apply_override_layer(&mut perms, everyone_id, &base.role_ids, member, section_ov);
    }
    if !channel_ov.is_empty() {
        apply_override_layer(&mut perms, everyone_id, &base.role_ids, member, channel_ov);
    }
    finalize_channel_perms(perms)
}

/// Effective server-wide permissions for `member` (0 if inactive).
pub fn resolve_server_permissions(db: &Connection, member: i64) -> Result<u64> {
    let base = load_member_base(db, member)?;
    Ok(if base.active { base.base_perms } else { 0 })
}

pub fn has_server_permission(db: &Connection, member: i64, perm: u64) -> Result<bool> {
    let perms = resolve_server_permissions(db, member)?;
    Ok((perms & perm) == perm)
}

fn load_section_overrides(db: &Connection, section_id: i64) -> Result<Overrides> {
    let mut stmt = db.prepare_cached(
        "SELECT target_type, target_id, allow_bits, deny_bits
         FROM section_overrides WHERE section_id = ?1",
    )?;
    let mut rows = stmt.query([section_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.extend(read_override(row, 0)?);
    }
    Ok(out)
}

/// What resolution needs to know about one channel, read in one statement.
enum ChannelLayers {
    Missing,
    Dm(i64, i64),
    Server {
        section: Option<i64>,
        section_ov: Overrides,
        channel_ov: Overrides,
    },
}

/// Kind 0: the channel's section overrides; 1: its channel overrides;
/// 2: its DM participants; 3: the channel itself with its section. `?1` is
/// the channel.
macro_rules! channel_layers_sql {
    () => {
        "SELECT 0, target_type, target_id, allow_bits, deny_bits
         FROM section_overrides
         WHERE section_id = (SELECT section_id FROM channel_sections WHERE channel_id = ?1)
         UNION ALL
         SELECT 1, target_type, target_id, allow_bits, deny_bits
         FROM channel_overrides WHERE channel_id = ?1
         UNION ALL
         SELECT 2, NULL, member_a, member_b, NULL FROM dm_channels WHERE channel_id = ?1
         UNION ALL
         SELECT 3, NULL, c.id, (SELECT section_id FROM channel_sections WHERE channel_id = c.id), NULL
         FROM channels c WHERE c.id = ?1"
    };
}

const CHANNEL_LAYERS_SQL: &str = channel_layers_sql!();

/// [`MEMBER_BASE_SQL`] and [`CHANNEL_LAYERS_SQL`] in one statement: kind 4
/// is the active member `?2` with the `everyone` role, kind 5 each of their
/// roles (ignored without a kind 4 row: an inactive member resolves to 0).
const MEMBER_CHANNEL_SQL: &str = concat!(
    "SELECT 4, m.rank = 'owner', e.id, e.permissions, NULL
     FROM members m JOIN roles e ON e.is_everyone = 1
     WHERE m.id = ?2 AND m.removed_at IS NULL
     UNION ALL
     SELECT 5, NULL, r.id, r.permissions, NULL
     FROM member_roles mr JOIN roles r ON r.id = mr.role_id
     WHERE mr.member_id = ?2
     UNION ALL ",
    channel_layers_sql!()
);

/// Collects the rows of [`CHANNEL_LAYERS_SQL`] (and the member rows of
/// [`MEMBER_CHANNEL_SQL`], into `base`).
fn read_layers(mut rows: rusqlite::Rows<'_>, mut base: Option<&mut MemberBase>) -> Result<ChannelLayers> {
    let (mut section_ov, mut channel_ov) = (Vec::new(), Vec::new());
    let (mut dm, mut exists, mut section) = (None, false, None);
    let mut roles = Vec::new();
    while let Some(row) = rows.next()? {
        match row.get::<_, i64>(0)? {
            0 => section_ov.extend(read_override(row, 1)?),
            1 => channel_ov.extend(read_override(row, 1)?),
            2 => dm = Some((row.get(2)?, row.get(3)?)),
            3 => {
                exists = true;
                section = row.get(3)?;
            }
            4 => {
                if let Some(base) = base.as_deref_mut() {
                    base.active = true;
                    base.owner = row.get(1)?;
                    base.everyone_id = row.get(2)?;
                    base.base_perms = (row.get::<_, i64>(3)? as u64) & ALL_PERMISSIONS;
                }
            }
            _ => roles.push((row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)),
        }
    }
    if let Some(base) = base
        && base.active
    {
        for (role, perms) in roles {
            base.add_role(role, perms);
        }
        base.finish();
    }
    // A DM is a DM whatever else is recorded for it (rc.4 checks DMs first).
    Ok(match dm {
        Some((a, b)) => ChannelLayers::Dm(a, b),
        None if !exists => ChannelLayers::Missing,
        None => ChannelLayers::Server {
            section,
            section_ov,
            channel_ov,
        },
    })
}

fn load_channel_layers(db: &Connection, channel: i64) -> Result<ChannelLayers> {
    let mut stmt = db.prepare_cached(CHANNEL_LAYERS_SQL)?;
    read_layers(stmt.query([channel])?, None)
}

/// The member (inactive when removed or unknown) and the channel, in one
/// statement.
fn load_member_and_channel(db: &Connection, member: i64, channel: i64) -> Result<(MemberBase, ChannelLayers)> {
    let mut base = MemberBase::INACTIVE;
    let mut stmt = db.prepare_cached(MEMBER_CHANNEL_SQL)?;
    let layers = read_layers(stmt.query(params![channel, member])?, Some(&mut base))?;
    Ok((base, layers))
}

/// Channel-scoped permissions of `base`'s member on a channel with `layers`.
fn layered_perms(member: i64, base: &MemberBase, layers: &ChannelLayers) -> u64 {
    match layers {
        // Even owners/administrators cannot access others' DMs.
        ChannelLayers::Dm(a, b) => dm_perms(member, *a, *b),
        ChannelLayers::Missing => 0,
        ChannelLayers::Server {
            section_ov,
            channel_ov,
            ..
        } => server_channel_perms(member, base, base.everyone_id, section_ov, channel_ov),
    }
}

/// Runs `work` inside one read transaction when `db` is not already in one:
/// its statements then read one consistent state, and share one read lock
/// instead of each taking (and on Windows, paying for) their own.
fn in_read_transaction<T>(db: &Connection, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if !db.is_autocommit() {
        return work(db);
    }
    let tx = db.unchecked_transaction()?;
    let out = work(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Effective channel-scoped permissions (`CHANNEL_SCOPED_MASK`) for `member` in `channel`.
/// Returns `Ok(0)` if the member is inactive, the channel does not exist, or the member
/// lacks access. For DMs, only the two participants have access (`VIEW_CHANNELS | SEND_MESSAGES`).
pub fn resolve_channel_permissions(db: &Connection, member: i64, channel: i64) -> Result<u64> {
    let (base, layers) = load_member_and_channel(db, member, channel)?;
    Ok(if base.active { layered_perms(member, &base, &layers) } else { 0 })
}

fn resolve_channel_permissions_with_base(
    db: &Connection,
    member: i64,
    base: &MemberBase,
    channel: i64,
) -> Result<u64> {
    Ok(layered_perms(member, base, &load_channel_layers(db, channel)?))
}

fn dm_perms(member: i64, a: i64, b: i64) -> u64 {
    if member == a || member == b {
        PERM_VIEW_CHANNELS | PERM_SEND_MESSAGES
    } else {
        0
    }
}

pub fn has_channel_permission(
    db: &Connection,
    member: i64,
    channel: i64,
    perm: u64,
) -> Result<bool> {
    let resolved = resolve_channel_permissions(db, member, channel)?;
    Ok((resolved & perm) == perm)
}

pub fn can_view_channel(db: &Connection, member: i64, channel: i64) -> Result<bool> {
    has_channel_permission(db, member, channel, PERM_VIEW_CHANNELS)
}

pub fn can_connect_voice(db: &Connection, member: i64, channel: i64) -> Result<bool> {
    has_channel_permission(
        db,
        member,
        channel,
        PERM_VIEW_CHANNELS | PERM_CONNECT_VOICE,
    )
}

/// Effective channel-scoped permissions for `member` at the section layer alone
/// (base `everyone` + assigned roles + `section_overrides`, with owner/admin override).
pub fn resolve_section_permissions(db: &Connection, member: i64, section_id: i64) -> Result<u64> {
    let base = load_member_base(db, member)?;
    if !base.active {
        return Ok(0);
    }
    let exists: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sections WHERE id = ?1)")?
        .query_row([section_id], |r| r.get(0))?;
    if !exists {
        return Ok(0);
    }
    if base.is_super() {
        return Ok(CHANNEL_SCOPED_MASK);
    }
    let sec_ov = load_section_overrides(db, section_id)?;
    Ok(server_channel_perms(member, &base, base.everyone_id, &sec_ov, &[]))
}

/// Effective permissions `member` holds across `section_id` and every non-DM
/// channel currently inside it. Returns `Ok(None)` if `member` cannot view the
/// section itself or cannot view any channel inside the section.
/// Used for section management view checks and section-override anti-escalation.
pub fn resolve_section_effective_permissions(
    db: &Connection,
    member: i64,
    section_id: i64,
) -> Result<Option<u64>> {
    let base = load_member_base(db, member)?;
    if !base.active {
        return Ok(None);
    }
    let exists: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sections WHERE id = ?1)")?
        .query_row([section_id], |r| r.get(0))?;
    if !exists {
        return Ok(None);
    }
    if base.is_super() {
        return Ok(Some(CHANNEL_SCOPED_MASK));
    }
    let sec_ov = load_section_overrides(db, section_id)?;
    let sec_final = server_channel_perms(member, &base, base.everyone_id, &sec_ov, &[]);
    if (sec_final & PERM_VIEW_CHANNELS) == 0 {
        return Ok(None);
    }
    let cids: Vec<i64> = {
        let mut stmt = db.prepare_cached(
            "SELECT cs.channel_id FROM channel_sections cs
             WHERE cs.section_id = ?1
               AND cs.channel_id NOT IN (SELECT channel_id FROM dm_channels)",
        )?;
        stmt.query_map([section_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut eff = sec_final;
    for cid in cids {
        let ch_perms = resolve_channel_permissions_with_base(db, member, &base, cid)?;
        if (ch_perms & PERM_VIEW_CHANNELS) == 0 {
            return Ok(None);
        }
        eff &= ch_perms;
    }
    Ok(Some(eff))
}

/// The built-in `everyone` role: id and permissions.
fn everyone_role(db: &Connection) -> Result<(i64, u64)> {
    let (id, perms): (i64, i64) = db
        .prepare_cached("SELECT id, permissions FROM roles WHERE is_everyone = 1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok((id, (perms as u64) & ALL_PERMISSIONS))
}

/// Whether posting an activity announcement for `room_id` into `target_channel`
/// is safe: `everyone` must be able to view `room_id` whenever `everyone` can
/// view `target_channel`, and every active member who can view `target_channel`
/// must also be able to view `room_id`.
///
/// Once `everyone` can view the room, a member can only fail to see it through
/// a `view_channels` deny on the room or its section that targets the member
/// or one of their (non-`everyone`) roles: every other step of resolution
/// keeps what `everyone` has. So only those members are resolved, in memory.
pub fn can_announce_room_in(db: &Connection, room_id: i64, target_channel: i64) -> Result<bool> {
    in_read_transaction(db, |db| announce_room_in(db, room_id, target_channel))
}

fn announce_room_in(db: &Connection, room_id: i64, target_channel: i64) -> Result<bool> {
    if !everyone_can_view_channel(db, room_id)? {
        return Ok(false);
    }
    let (everyone_id, _) = everyone_role(db)?;
    let mut denied_members = BTreeSet::new();
    let mut denied_roles = BTreeSet::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT target_type, target_id, allow_bits, deny_bits FROM channel_overrides
             WHERE channel_id = ?1 AND (deny_bits & ?2) != 0
             UNION ALL
             SELECT target_type, target_id, allow_bits, deny_bits FROM section_overrides
             WHERE section_id = (SELECT section_id FROM channel_sections WHERE channel_id = ?1)
               AND (deny_bits & ?2) != 0",
        )?;
        let mut rows = stmt.query(params![room_id, PERM_VIEW_CHANNELS as i64])?;
        while let Some(row) = rows.next()? {
            match read_override(row, 0)? {
                Some(o) if o.kind == TargetKind::Member => {
                    denied_members.insert(o.id);
                }
                Some(o) if o.id != everyone_id => {
                    denied_roles.insert(o.id);
                }
                _ => {}
            }
        }
    }
    if !denied_roles.is_empty() {
        let mut stmt = db.prepare_cached("SELECT member_id FROM member_roles WHERE role_id = ?1")?;
        for role in denied_roles {
            let mut rows = stmt.query([role])?;
            while let Some(row) = rows.next()? {
                denied_members.insert(row.get(0)?);
            }
        }
    }
    if denied_members.is_empty() {
        return Ok(true);
    }
    let candidates: Vec<i64> = denied_members.into_iter().collect();
    let snapshot = PermissionSnapshot::load(db, &candidates, Some(&[room_id, target_channel]))?;
    Ok(candidates
        .iter()
        .all(|&m| !snapshot.can_view(m, target_channel) || snapshot.can_view(m, room_id)))
}

/// Whether the built-in `everyone` role alone has `view_channels` on `channel`
/// (non-DM server channel). Used for unauthenticated invite previews and public
/// join-announcement channel selection.
pub fn everyone_can_view_channel(db: &Connection, channel: i64) -> Result<bool> {
    in_read_transaction(db, |db| everyone_views(db, channel))
}

fn everyone_views(db: &Connection, channel: i64) -> Result<bool> {
    let (section_ov, channel_ov) = match load_channel_layers(db, channel)? {
        ChannelLayers::Dm(..) => return Ok(false),
        ChannelLayers::Missing => (Vec::new(), Vec::new()),
        ChannelLayers::Server {
            section_ov,
            channel_ov,
            ..
        } => (section_ov, channel_ov),
    };
    let (everyone_id, everyone_perms) = everyone_role(db)?;
    if (everyone_perms & PERM_ADMINISTRATOR) != 0 {
        return Ok(true);
    }
    let mut perms = everyone_perms & CHANNEL_SCOPED_MASK;
    apply_override_layer(&mut perms, everyone_id, &[], -1, &section_ov);
    apply_override_layer(&mut perms, everyone_id, &[], -1, &channel_ov);
    Ok((perms & PERM_VIEW_CHANNELS) != 0)
}

/// Batched effective permissions for `member` across all visible server channels,
/// for `my_permissions`, `list_channels`, and bulk channel filtering.
pub struct ResolvedMemberPermissions {
    pub is_owner: bool,
    pub highest_role_position: i64,
    pub server_perms: u64,
    pub channels: BTreeMap<i64, u64>,
}

pub fn resolve_all_for_member(
    db: &Connection,
    member: i64,
) -> Result<ResolvedMemberPermissions> {
    let base = load_member_base(db, member)?;
    if !base.active {
        return Ok(ResolvedMemberPermissions {
            is_owner: false,
            highest_role_position: 0,
            server_perms: 0,
            channels: BTreeMap::new(),
        });
    }
    let highest_pos = highest_assigned_role_position(db, member)?;
    let is_super = base.is_super();

    // Load all non-DM channels and their optional section_id.
    let mut ch_stmt = db.prepare_cached(
        "SELECT c.id, cs.section_id
         FROM channels c
         LEFT JOIN channel_sections cs ON cs.channel_id = c.id
         WHERE c.id NOT IN (SELECT channel_id FROM dm_channels)
         ORDER BY c.position, c.id",
    )?;
    let ch_rows: Vec<(i64, Option<i64>)> = ch_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let mut channels = BTreeMap::new();
    if is_super {
        for (cid, _) in ch_rows {
            channels.insert(cid, CHANNEL_SCOPED_MASK);
        }
        return Ok(ResolvedMemberPermissions {
            is_owner: base.owner,
            highest_role_position: highest_pos,
            server_perms: ALL_PERMISSIONS,
            channels,
        });
    }

    // Batch-load all section and channel overrides once.
    let sec_map = load_all_overrides(db, "section_overrides", "section_id")?;
    let ch_map = load_all_overrides(db, "channel_overrides", "channel_id")?;
    for (cid, sec_id) in ch_rows {
        let sec_ov = sec_id.and_then(|s| sec_map.get(&s)).map_or(&[][..], Vec::as_slice);
        let ch_ov = ch_map.get(&cid).map_or(&[][..], Vec::as_slice);
        let final_perms = server_channel_perms(member, &base, base.everyone_id, sec_ov, ch_ov);
        if (final_perms & PERM_VIEW_CHANNELS) != 0 {
            channels.insert(cid, final_perms);
        }
    }

    Ok(ResolvedMemberPermissions {
        is_owner: base.owner,
        highest_role_position: highest_pos,
        server_perms: base.base_perms,
        channels,
    })
}

/// Every row of `table` (`section_overrides` / `channel_overrides`), by `key`.
fn load_all_overrides(
    db: &Connection,
    table: &'static str,
    key: &'static str,
) -> Result<HashMap<i64, Overrides>> {
    let mut out: HashMap<i64, Overrides> = HashMap::new();
    let sql = format!("SELECT {key}, target_type, target_id, allow_bits, deny_bits FROM {table}");
    let mut stmt = db.prepare_cached(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(o) = read_override(row, 1)? {
            out.entry(row.get(0)?).or_default().push(o);
        }
    }
    Ok(out)
}

/// Filter `channels` to those among them that `member` can view (text, voice, or DM).
pub fn filter_viewable_channels(
    db: &Connection,
    member: i64,
    channels: &[i64],
) -> Result<std::collections::HashSet<i64>> {
    let mut out = std::collections::HashSet::new();
    if channels.is_empty() {
        return Ok(out);
    }
    let view = |base: &MemberBase, layers: &ChannelLayers| {
        (layered_perms(member, base, layers) & PERM_VIEW_CHANNELS) != 0
    };
    let first = channels[0];
    if channels.len() == 1 {
        // One statement: no transaction to open.
        let (base, layers) = load_member_and_channel(db, member, first)?;
        if base.active && view(&base, &layers) {
            out.insert(first);
        }
        return Ok(out);
    }
    in_read_transaction(db, |db| {
        let (base, layers) = load_member_and_channel(db, member, first)?;
        if !base.active {
            return Ok(out);
        }
        if view(&base, &layers) {
            out.insert(first);
        }
        for &channel in &channels[1..] {
            if view(&base, &load_channel_layers(db, channel)?) {
                out.insert(channel);
            }
        }
        Ok(out)
    })
}

/// All chat channel IDs (text, voice, and DMs) that `member` can currently view.
pub fn all_viewable_chat_channel_ids(db: &Connection, member: i64) -> Result<Vec<i64>> {
    let resolved = resolve_all_for_member(db, member)?;
    if resolved.server_perms == 0 && !active(db, member)? {
        return Ok(Vec::new());
    }
    let mut ids: BTreeSet<i64> = resolved.channels.keys().copied().collect();
    let mut dm_stmt = db.prepare_cached(
        "SELECT channel_id FROM dm_channels WHERE member_a = ?1 OR member_b = ?1",
    )?;
    let mut rows = dm_stmt.query([member])?;
    while let Some(row) = rows.next()? {
        ids.insert(row.get(0)?);
    }
    Ok(ids.into_iter().collect())
}

/// Above this many members a snapshot loads every active member and role
/// assignment in one scan; at or below it, just the listed members in one
/// statement.
const SNAPSHOT_BULK_MEMBERS: usize = 16;

/// Every active member with their roles, in one scan, kept when `keep` says so.
fn load_bases_scan(
    db: &Connection,
    everyone_id: i64,
    everyone_perms: u64,
    keep: impl Fn(i64) -> bool,
) -> Result<HashMap<i64, MemberBase>> {
    let mut bases = HashMap::new();
    let mut stmt = db.prepare_cached("SELECT id, rank = 'owner' FROM members WHERE removed_at IS NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        if keep(id) {
            bases.insert(
                id,
                MemberBase {
                    active: true,
                    owner: row.get(1)?,
                    everyone_id,
                    role_ids: Vec::new(),
                    base_perms: everyone_perms,
                },
            );
        }
    }
    let mut stmt = db.prepare_cached(
        "SELECT mr.member_id, r.id, r.permissions
         FROM member_roles mr
         JOIN roles r ON r.id = mr.role_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if let Some(base) = bases.get_mut(&row.get::<_, i64>(0)?) {
            base.add_role(row.get(1)?, row.get(2)?);
        }
    }
    for base in bases.values_mut() {
        base.finish();
    }
    Ok(bases)
}

/// The listed members (active ones only) with their roles, in one statement.
fn load_bases_listed(
    db: &Connection,
    everyone_id: i64,
    everyone_perms: u64,
    members: &[i64],
) -> Result<HashMap<i64, MemberBase>> {
    let mut bases: HashMap<i64, MemberBase> = HashMap::with_capacity(members.len());
    let ids = serde_json::to_string(members)?;
    let mut stmt = db.prepare_cached(
        "SELECT m.id, m.rank = 'owner', r.id, r.permissions
         FROM members m
         LEFT JOIN member_roles mr ON mr.member_id = m.id
         LEFT JOIN roles r ON r.id = mr.role_id
         WHERE m.id IN (SELECT value FROM json_each(?1)) AND m.removed_at IS NULL",
    )?;
    let mut rows = stmt.query([ids])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let owner: bool = row.get(1)?;
        let base = bases.entry(id).or_insert_with(|| MemberBase {
            active: true,
            owner,
            everyone_id,
            role_ids: Vec::new(),
            base_perms: everyone_perms,
        });
        if let Some(role) = row.get::<_, Option<i64>>(2)? {
            base.add_role(role, row.get(3)?);
        }
    }
    for base in bases.values_mut() {
        base.finish();
    }
    Ok(bases)
}

/// Everything channel-permission resolution reads, loaded once, so many
/// members and channels can be resolved in memory: the section-move and
/// access-diff snapshots, `can_announce_room_in`, voice rosters, and (loaded
/// whole) the host's [`PermissionCache`]. Resolves exactly like
/// `resolve_channel_permissions` and `resolve_all_for_member`, for the members
/// and channels it was loaded for (0 for any other).
pub struct PermissionSnapshot {
    everyone_id: i64,
    bases: HashMap<i64, MemberBase>,
    /// Non-DM channels with their section.
    channels: HashMap<i64, Option<i64>>,
    dms: HashMap<i64, (i64, i64)>,
    section_overrides: HashMap<i64, Overrides>,
    channel_overrides: HashMap<i64, Overrides>,
}

impl PermissionSnapshot {
    /// Loads the state for `members` on `channels` (every channel when `None`).
    pub fn load(db: &Connection, members: &[i64], channels: Option<&[i64]>) -> Result<Self> {
        in_read_transaction(db, |db| Self::load_in(db, members, channels))
    }

    fn load_in(db: &Connection, members: &[i64], channels: Option<&[i64]>) -> Result<Self> {
        let (everyone_id, everyone_perms) = everyone_role(db)?;
        let bases = if members.len() > SNAPSHOT_BULK_MEMBERS {
            let wanted: HashSet<i64> = members.iter().copied().collect();
            load_bases_scan(db, everyone_id, everyone_perms, |id| wanted.contains(&id))?
        } else if members.is_empty() {
            HashMap::new()
        } else {
            load_bases_listed(db, everyone_id, everyone_perms, members)?
        };
        Self::load_channels(db, everyone_id, bases, channels)
    }

    /// Loads every active member on every channel: the whole permission state.
    pub fn load_all(db: &Connection) -> Result<Self> {
        in_read_transaction(db, |db| {
            let (everyone_id, everyone_perms) = everyone_role(db)?;
            let bases = load_bases_scan(db, everyone_id, everyone_perms, |_| true)?;
            Self::load_channels(db, everyone_id, bases, None)
        })
    }

    fn load_channels(
        db: &Connection,
        everyone_id: i64,
        bases: HashMap<i64, MemberBase>,
        channels: Option<&[i64]>,
    ) -> Result<Self> {
        let mut snapshot = Self {
            everyone_id,
            bases,
            channels: HashMap::new(),
            dms: HashMap::new(),
            section_overrides: HashMap::new(),
            channel_overrides: HashMap::new(),
        };
        match channels {
            Some(channels) => {
                for &channel in channels {
                    match load_channel_layers(db, channel)? {
                        ChannelLayers::Missing => {}
                        ChannelLayers::Dm(a, b) => {
                            snapshot.dms.insert(channel, (a, b));
                        }
                        ChannelLayers::Server {
                            section,
                            section_ov,
                            channel_ov,
                        } => {
                            snapshot.channels.insert(channel, section);
                            if let Some(section) = section {
                                snapshot.section_overrides.insert(section, section_ov);
                            }
                            snapshot.channel_overrides.insert(channel, channel_ov);
                        }
                    }
                }
            }
            None => {
                let mut stmt =
                    db.prepare_cached("SELECT channel_id, member_a, member_b FROM dm_channels")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    snapshot.dms.insert(row.get(0)?, (row.get(1)?, row.get(2)?));
                }
                let mut stmt = db.prepare_cached(
                    "SELECT c.id, cs.section_id
                     FROM channels c
                     LEFT JOIN channel_sections cs ON cs.channel_id = c.id",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let id: i64 = row.get(0)?;
                    if !snapshot.dms.contains_key(&id) {
                        snapshot.channels.insert(id, row.get(1)?);
                    }
                }
                snapshot.section_overrides =
                    load_all_overrides(db, "section_overrides", "section_id")?;
                snapshot.channel_overrides =
                    load_all_overrides(db, "channel_overrides", "channel_id")?;
            }
        }
        Ok(snapshot)
    }

    fn server_channel_perms(&self, member: i64, base: &MemberBase, section: Option<i64>, channel: i64) -> u64 {
        let section_ov = section
            .and_then(|s| self.section_overrides.get(&s))
            .map_or(&[][..], Vec::as_slice);
        let channel_ov = self.channel_overrides.get(&channel).map_or(&[][..], Vec::as_slice);
        server_channel_perms(member, base, self.everyone_id, section_ov, channel_ov)
    }

    /// Whether `member` is an active member the snapshot was loaded for.
    pub fn is_active(&self, member: i64) -> bool {
        self.bases.get(&member).is_some_and(|b| b.active)
    }

    /// `resolve_channel_permissions(member, channel)` as loaded (0 for a
    /// member or channel the snapshot was not loaded for).
    pub fn channel_permissions(&self, member: i64, channel: i64) -> u64 {
        let Some(base) = self.bases.get(&member).filter(|b| b.active) else {
            return 0;
        };
        if let Some(&(a, b)) = self.dms.get(&channel) {
            return dm_perms(member, a, b);
        }
        match self.channels.get(&channel) {
            Some(&section) => self.server_channel_perms(member, base, section, channel),
            None => 0,
        }
    }

    /// `resolve_channel_permissions(member, channel)`: same as `channel_permissions`.
    pub fn resolve_channel(&self, member: i64, channel: i64) -> u64 {
        self.channel_permissions(member, channel)
    }

    /// `has_channel_permission(member, channel, perm)` as loaded.
    pub fn has_channel_permission(&self, member: i64, channel: i64, perm: u64) -> bool {
        (self.channel_permissions(member, channel) & perm) == perm
    }

    /// `can_view_channel` as loaded.
    pub fn can_view(&self, member: i64, channel: i64) -> bool {
        self.has_channel_permission(member, channel, PERM_VIEW_CHANNELS)
    }

    /// `can_connect_voice` as loaded.
    pub fn can_connect_voice(&self, member: i64, channel: i64) -> bool {
        self.has_channel_permission(member, channel, PERM_VIEW_CHANNELS | PERM_CONNECT_VOICE)
    }

    /// `filter_viewable_channels` as loaded.
    pub fn filter_viewable(&self, member: i64, channels: &[i64]) -> HashSet<i64> {
        channels
            .iter()
            .copied()
            .filter(|&c| self.can_view(member, c))
            .collect()
    }

    /// `resolve_all_for_member(member).channels`, limited to the loaded channels.
    pub fn viewable_channels(&self, member: i64) -> BTreeMap<i64, u64> {
        let mut out = BTreeMap::new();
        let Some(base) = self.bases.get(&member).filter(|b| b.active) else {
            return out;
        };
        for (&cid, &section) in &self.channels {
            let perms = self.server_channel_perms(member, base, section, cid);
            if (perms & PERM_VIEW_CHANNELS) != 0 {
                out.insert(cid, perms);
            }
        }
        out
    }
}

/// The permission state's generation: a value that every change to a table
/// channel-permission resolution reads replaces, in the same transaction
/// (`permission_generation` triggers, see `accounts::schema`). Equal
/// generations mean equal permission state, whichever connection or process
/// made the change, raw SQL included.
pub fn permission_generation(db: &Connection) -> Result<i64> {
    Ok(db
        .prepare_cached("SELECT generation FROM permission_generation WHERE id = 1")?
        .query_row([], |r| r.get(0))?)
}

/// Generations a [`PermissionCache`] keeps: the current one and the one
/// before it, so read transactions opened just before a change and those
/// opened just after it do not evict each other's snapshot.
const CACHED_GENERATIONS: usize = 2;

/// The host's whole-state [`PermissionSnapshot`], shared by every reader and
/// keyed by [`permission_generation`], so fan-out paths (`events.wait`,
/// presence) resolve permissions in memory. Never stale: each lookup reads the
/// generation on the caller's connection (inside the caller's transaction when
/// there is one) and only a snapshot loaded at exactly that generation answers.
#[derive(Default)]
pub struct PermissionCache {
    entries: std::sync::RwLock<Vec<(i64, std::sync::Arc<PermissionSnapshot>)>>,
    build: std::sync::Mutex<()>,
    loads: std::sync::atomic::AtomicU64,
}

impl PermissionCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn cached(&self, generation: i64) -> Option<std::sync::Arc<PermissionSnapshot>> {
        self.entries
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(g, _)| *g == generation)
            .map(|(_, s)| s.clone())
    }

    /// The permission state as `db` reads it now.
    pub fn snapshot(&self, db: &Connection) -> Result<std::sync::Arc<PermissionSnapshot>> {
        let generation = permission_generation(db)?;
        if let Some(hit) = self.cached(generation) {
            return Ok(hit);
        }
        // One load per generation: concurrent misses wait for it.
        let _build = self.build.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = self.cached(generation) {
            return Ok(hit);
        }
        // The generation and the state it names, read in one transaction.
        let (generation, snapshot) = in_read_transaction(db, |db| {
            Ok((permission_generation(db)?, PermissionSnapshot::load_all(db)?))
        })?;
        self.loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let snapshot = std::sync::Arc::new(snapshot);
        let mut entries = self.entries.write().unwrap_or_else(|p| p.into_inner());
        entries.retain(|(g, _)| *g != generation);
        entries.insert(0, (generation, snapshot.clone()));
        entries.truncate(CACHED_GENERATIONS);
        Ok(snapshot)
    }

    /// How many whole-state loads this cache has made (diagnostics, tests).
    pub fn loads(&self) -> u64 {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Whether going from `old` to `new` role permissions can take any channel's
/// `view_channels` or `connect_voice` away (resolution only grows with bits).
pub fn role_edit_can_lose_access(old: u64, new: u64) -> bool {
    (old & !new & (PERM_VIEW_CHANNELS | PERM_CONNECT_VOICE | PERM_ADMINISTRATOR)) != 0
}

/// Whether replacing an override's `(allow, deny)` can take `view_channels` or
/// `connect_voice` away: only dropping an allow or adding a deny of one can.
pub fn override_edit_can_lose_access(old: (u64, u64), new: (u64, u64)) -> bool {
    (((old.0 & !new.0) | (new.1 & !old.1)) & (PERM_VIEW_CHANNELS | PERM_CONNECT_VOICE)) != 0
}

/// Computes `access_lost` (`[{"member_id": m, "channel_id": c}, ...]`) across `members`
/// by diffing viewable non-DM channels before and after `change`, clearing `workspace_presence`
/// for any voice channel a member can no longer connect to.
pub fn access_diff_members(
    db: &Connection,
    members: &[i64],
    change: impl FnOnce() -> Result<()>,
) -> Result<Vec<serde_json::Value>> {
    access_diff_members_in(db, members, None, change)
}

/// `access_diff_members` for a `change` that can only alter access to
/// `channels` (`None`: any channel). Loads the permission state once before
/// and once after `change` instead of once per member.
pub fn access_diff_members_in(
    db: &Connection,
    members: &[i64],
    channels: Option<&[i64]>,
    change: impl FnOnce() -> Result<()>,
) -> Result<Vec<serde_json::Value>> {
    if members.is_empty() {
        change()?;
        return Ok(Vec::new());
    }
    let snapshot = PermissionSnapshot::load(db, members, channels)?;
    let before: Vec<(i64, BTreeMap<i64, u64>)> = members
        .iter()
        .map(|&m| (m, snapshot.viewable_channels(m)))
        .collect();
    drop(snapshot);
    change()?;
    let snapshot = PermissionSnapshot::load(db, members, channels)?;
    let mut lost = Vec::new();
    for (member, old_channels) in before {
        let after = snapshot.viewable_channels(member);
        for (&channel, &old_perms) in &old_channels {
            let new_perms = after.get(&channel).copied().unwrap_or(0);
            let lost_view = (old_perms & PERM_VIEW_CHANNELS) != 0
                && (new_perms & PERM_VIEW_CHANNELS) == 0;
            let lost_connect = (old_perms & PERM_CONNECT_VOICE) != 0
                && (new_perms & PERM_CONNECT_VOICE) == 0;
            if lost_view || lost_connect {
                db.execute(
                    "UPDATE workspace_presence SET voice_channel=NULL, voice_join_seq=NULL
                     WHERE voice_channel=?1
                     AND token_hash IN (SELECT token_hash FROM sessions WHERE member_id=?2)",
                    params![channel, member],
                )?;
            }
            if lost_view {
                lost.push(serde_json::json!({"member_id": member, "channel_id": channel}));
            }
        }
    }
    Ok(lost)
}
