using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool SetProp(IntPtr window, string key, IntPtr value);

        readonly TreeView onlineTree = new BufferedTreeView {
            Dock = DockStyle.Fill, BorderStyle = BorderStyle.None,
            AccessibleName = "Online members grouped by role", ShowLines = false, ShowRootLines = false,
            FullRowSelect = true, DrawMode = TreeViewDrawMode.OwnerDrawAll, ItemHeight = Dpi.S(38), Indent = 0
        };
        readonly Label rosterStatus = LabelFor("Loading members…");
        readonly Label rosterCountLabel = LabelFor("");
        readonly Stopwatch sinceRoster = new Stopwatch();
        readonly string rosterClient = Guid.NewGuid().ToString("N");
        Task rosterRequest = Task.FromResult(0);
        int rosterSession;
        Member[] onlineMembers;
        TreeNode hoveredRosterNode;
        TableLayoutPanel rosterPane;
        bool rosterOpen = true, theaterMode;
        string lastStageSignature, lastRosterVisualSignature;
        PopoverForm memberProfilePopover;
        long memberProfileId;
        int memberProfileClosed;

        readonly TableLayoutPanel voiceView = Grid(1, 2);
        readonly Label roomTitle = LabelFor("");
        readonly Panel playbackStage = new Panel {
            Dock = DockStyle.Fill, Margin = Padding.Empty, Tag = "stream-hero",
            AccessibleName = "Live stream playback", Visible = false
        };
        readonly FlowLayoutPanel tiles = new BufferedFlowPanel {
            Dock = DockStyle.Fill, Margin = Padding.Empty,
            AutoScroll = true, AccessibleName = "Voice participants"
        };
        Panel voiceHeaderIcon, viewSegmented, streamHero, streamHeroTop, streamHeroBar, streamPickerBar, voiceFooterBar, stageMainHost, stageStripHost;
        FlowLayoutPanel streamAudioGroup, streamActionGroup;
        SegmentedTabButton gridViewBtn, streamViewBtn;
        ChromeButton streamGameAudioBtn, streamSwitchBtn, theaterBtn;
        GainSlider streamVolSlider;
        Label streamVolLabel;
        bool compactTiles, focusStream, syncingStreamVol;

        sealed class SegmentedTabButton : Button
        {
            public bool Selected, ShowDot;
            bool hot;
            public SegmentedTabButton(string text, bool showDot = false)
            {
                Text = text; ShowDot = showDot; UseMnemonic = false;
                AutoSize = false; Height = Dpi.S(24); Margin = Padding.Empty;
                FlatStyle = FlatStyle.Flat; FlatAppearance.BorderSize = 0;
                Cursor = Cursors.Hand;
                SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
            }
            public void Fit(Font font)
            {
                Font = font;
                int w = TextRenderer.MeasureText(Text, font, new Size(Dpi.S(200), Height), TextFormatFlags.NoPadding | TextFormatFlags.SingleLine).Width;
                Width = w + Dpi.S(ShowDot ? 30 : 20);
            }
            protected override void OnMouseEnter(EventArgs e) { base.OnMouseEnter(e); hot = true; Invalidate(); }
            protected override void OnMouseLeave(EventArgs e) { base.OnMouseLeave(e); hot = false; Invalidate(); }
            protected override void OnPaint(PaintEventArgs e)
            {
                var app = FindForm() as ChatForm;
                if (app == null || app.palette == null || Width < 10 || Height < 10) { base.OnPaint(e); return; }
                var p = app.palette; var g = e.Graphics;
                var bg = Parent == null ? p.Canvas : Parent.BackColor;
                g.Clear(bg); g.SmoothingMode = SmoothingMode.AntiAlias;
                if (Selected) {
                    using (var path = Rounded(new Rectangle(0, 0, Width - 1, Height - 1), Dpi.S(8)))
                    using (var fill = new SolidBrush(p.Elevated)) g.FillPath(fill, path);
                }
                Color ink = !Enabled ? p.TextDim : Selected || hot ? p.Text : p.TextSecondary;
                int x = Dpi.S(10);
                if (ShowDot) {
                    int d = Dpi.S(6);
                    using (var dot = new SolidBrush(Enabled ? p.Stream : p.TextDim))
                        g.FillEllipse(dot, x, (Height - d) / 2, d, d);
                    x += Dpi.S(11);
                }
                TextRenderer.DrawText(g, Text, Font, new Rectangle(x, 0, Math.Max(1, Width - x - Dpi.S(8)), Height), ink,
                    TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine);
                if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(g, Rectangle.Inflate(ClientRectangle, -2, -2), ink, bg);
            }
        }

        Control BuildOnlineMembers()
        {
            rosterPane = Grid(1, 3); rosterPane.Tag = "roster"; rosterPane.Margin = Padding.Empty;
            rosterPane.Padding = new Padding(1, 0, 0, 0);
            rosterPane.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline)) e.Graphics.DrawLine(pen, 0, 0, 0, rosterPane.Height);
            };
            rosterPane.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(44)));
            rosterPane.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            rosterPane.RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            var header = Grid(2, 1); header.Tag = "roster"; header.Margin = Padding.Empty;
            header.Padding = Dpi.Pad(14, 0, 14, 1);
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            header.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline)) e.Graphics.DrawLine(pen, 0, header.Height - 1, header.Width, header.Height - 1);
            };
            var title = LabelFor("Online"); title.Font = fontSmallBold; title.Tag = "secondary";
            title.Margin = Padding.Empty; title.Anchor = AnchorStyles.Left;
            rosterCountLabel.Font = fontMicroBold; rosterCountLabel.Tag = "muted";
            rosterCountLabel.Margin = Padding.Empty; rosterCountLabel.Anchor = AnchorStyles.Right;
            header.Controls.Add(title, 0, 0);
            header.Controls.Add(rosterCountLabel, 1, 0);
            rosterPane.Controls.Add(header, 0, 0);

            rosterStatus.Tag = "muted"; rosterStatus.Font = fontSmall;
            rosterStatus.Margin = Dpi.Pad(14, 10, 10, 4);
            rosterPane.Controls.Add(rosterStatus, 0, 1);

            var treeWrap = new BufferedPanel { Dock = DockStyle.Fill, Tag = "roster", Padding = Dpi.Pad(10, 4, 10, 8), Margin = Padding.Empty };
            onlineTree.Tag = "roster";
            onlineTree.MouseMove += (s, e) => {
                var hit = onlineTree.GetNodeAt(e.Location);
                onlineTree.Cursor = hit != null && hit.Tag is Member ? Cursors.Hand : Cursors.Default;
                if (hit != hoveredRosterNode) { hoveredRosterNode = hit; onlineTree.Invalidate(); }
            };
            onlineTree.MouseLeave += (s, e) => {
                onlineTree.Cursor = Cursors.Default;
                if (hoveredRosterNode != null) { hoveredRosterNode = null; onlineTree.Invalidate(); }
            };
            onlineTree.NodeMouseClick += (s, e) => {
                var person = e.Node == null ? null : e.Node.Tag as Member;
                if (person == null) return;
                if (e.Button == MouseButtons.Left || e.Button == MouseButtons.Right)
                    ShowMemberProfile(person, onlineTree, onlineTree.PointToScreen(e.Location));
            };
            onlineTree.HandleCreated += (s, e) => {
                Dpi.EnableTreeDoubleBuffer(onlineTree);
                if (palette != null) ThemeScroll(onlineTree.Handle, palette);
            };
            onlineTree.DrawNode += (s, e) => {
                if (palette == null || e.Bounds.Height < 1) return;
                var row = new Rectangle(0, e.Bounds.Top, onlineTree.ClientSize.Width, e.Bounds.Height);
                var person = e.Node.Tag as Member;
                var g = e.Graphics;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                using (var brush = new SolidBrush(onlineTree.BackColor)) g.FillRectangle(brush, row);
                if (person == null) {
                    string display = e.Node.Text.Replace("  ·  ", " — ").ToUpperInvariant();
                    var labelRect = new Rectangle(Dpi.S(6), row.Bottom - Dpi.S(20), Math.Max(1, row.Width - Dpi.S(10)), Dpi.S(16));
                    TextRenderer.DrawText(g, display, fontSection, labelRect, palette.Muted,
                        TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
                    return;
                }
                if (hoveredRosterNode == e.Node && row.Width > Dpi.S(12)) {
                    using (var path = Rounded(new Rectangle(0, row.Top + 1, row.Width - 1, row.Height - 2), Dpi.S(10)))
                    using (var fill = new SolidBrush(Palette.Mix(onlineTree.BackColor, palette.Text, .04))) g.FillPath(fill, path);
                }
                bool inVoice = voiceConnected && mediaRoom != null && VoiceParticipants().Any(v => v.member_id == person.member_id);
                bool streaming = inVoice && MemberIsStreaming(person.member_id);
                bool isSelf = person.member_id == ownMemberId;
                bool selfMuted = inVoice && isSelf && (muted || deafened);
                int userVol = isSelf ? 100 : GetUserVolume(person.member_id);
                bool localMuted = !isSelf && userVol == 0;
                int avD = Dpi.S(28);
                int avX = Dpi.S(6), avY = row.Y + (row.Height - avD) / 2;
                DrawAvatar(g, new Rectangle(avX, avY, avD, avD), person);
                if (streaming) {
                    using (var ring = new Pen(palette.Voice, Dpi.Sf(1.5f))) g.DrawEllipse(ring, avX - 1, avY - 1, avD + 2, avD + 2);
                }
                int cutD = Dpi.S(10), dotD = Dpi.S(6);
                using (var cutout = new SolidBrush(onlineTree.BackColor)) g.FillEllipse(cutout, avX + Dpi.S(19), avY + Dpi.S(19), cutD, cutD);
                using (var dot = new SolidBrush(palette.Voice)) g.FillEllipse(dot, avX + Dpi.S(21), avY + Dpi.S(21), dotD, dotD);

                int textLeft = avX + Dpi.S(37);
                int trailingW = (inVoice || localMuted) ? Dpi.S(22) : Dpi.S(6);
                int availW = Math.Max(1, row.Width - textLeft - trailingW);
                var flags = TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis;
                int topH = Dpi.S(17), subY = row.Y + Dpi.S(20), subH = Math.Max(1, row.Height - Dpi.S(22));
                int nameW = TextRenderer.MeasureText(g, person.display_name, fontCompactBold, new Size(availW, topH), flags).Width;
                int drawNameW = isSelf ? Math.Min(nameW + Dpi.S(2), Math.Max(1, availW - Dpi.S(26))) : availW;
                TextRenderer.DrawText(g, person.display_name, fontCompactBold, new Rectangle(textLeft, row.Y + Dpi.S(3), drawNameW, topH), palette.Text, flags);
                if (isSelf && textLeft + drawNameW + Dpi.S(20) <= row.Right - trailingW) {
                    TextRenderer.DrawText(g, "you", fontMicro, new Rectangle(textLeft + drawNameW + Dpi.S(4), row.Y + Dpi.S(4), Dpi.S(24), Dpi.S(15)), palette.Muted, flags);
                }

                string activity = "Online";
                Color actColor = palette.Muted;
                if (inVoice) {
                    if (streaming) { activity = "In " + mediaRoom.name + " · Live"; actColor = palette.Voice; }
                    else if (selfMuted) activity = "In " + mediaRoom.name + (deafened ? " · Deafened" : " · Muted");
                    else if (localMuted) { activity = "In " + mediaRoom.name + " · Muted"; actColor = palette.Danger; }
                    else if (!isSelf && userVol != 100) activity = "In " + mediaRoom.name + " · " + userVol + "%";
                    else activity = "In " + mediaRoom.name;
                } else if (localMuted) {
                    activity = "Online · Muted"; actColor = palette.Danger;
                }
                TextRenderer.DrawText(g, activity, fontMicro, new Rectangle(textLeft, subY, availW, subH), actColor, flags);

                if (inVoice || localMuted) {
                    int ic = Dpi.S(13);
                    var iconRect = new Rectangle(row.Right - ic - Dpi.S(6), row.Y + (row.Height - ic) / 2, ic, ic);
                    if (localMuted) StudioIcons.Draw(g, "speaker-off", iconRect, palette.Danger, Dpi.Sf(1.75f));
                    else if (streaming) StudioIcons.Draw(g, "screen", iconRect, palette.Stream, Dpi.Sf(1.7f));
                    else if (selfMuted) StudioIcons.Draw(g, "mic-off", iconRect, palette.Danger, Dpi.Sf(1.8f));
                    else StudioIcons.Draw(g, "speaker-short", iconRect, palette.Muted, Dpi.Sf(1.65f));
                }
                if (onlineTree.Focused && e.Node == onlineTree.SelectedNode)
                    ControlPaint.DrawFocusRectangle(g, Rectangle.Inflate(row, -1, -1));
            };
            treeWrap.Controls.Add(onlineTree);
            rosterPane.Controls.Add(treeWrap, 0, 2);
            return rosterPane;
        }

        void ToggleRoster()
        {
            rosterOpen = !rosterOpen;
            if (rosterOpen) theaterMode = false;
            ApplyRosterVisibility();
        }
        void ToggleTheater()
        {
            theaterMode = !theaterMode;
            rosterOpen = !theaterMode;
            ApplyRosterVisibility();
        }
        void ApplyRosterVisibility()
        {
            if (mainGrid != null && mainGrid.ColumnStyles.Count > 1)
                mainGrid.ColumnStyles[1].Width = rosterOpen ? Dpi.S(208) : 0;
            if (rosterPane != null) rosterPane.Visible = rosterOpen;
            membersToggle.Active = rosterOpen;
            membersToggle.Invalidate();
            if (theaterBtn != null) { theaterBtn.Active = theaterMode; theaterBtn.Invalidate(); }
            CenterTiles();
        }

        Task RefreshOnlineMembers(bool takeover = false)
        {
            long? roomId = voiceConnected && mediaRoom != null ? (long?)mediaRoom.channel_id : null;
            rosterRequest = ReadOnlineMembers(rosterRequest, membership, rosterSession, roomId, takeover);
            return rosterRequest;
        }

        async Task ReadOnlineMembers(Task previous, string path, int session, long? roomId, bool takeover)
        {
            await previous;
            if (path == null || session != rosterSession || IsDisposed) return;
            sinceRoster.Restart();
            try {
                var reply = await client.Call<DirectoryReply>(path, "account", new {
                    op = "online_members", client_id = rosterClient, voice_channel = roomId, takeover
                });
                if (session == rosterSession && !IsDisposed) {
                    if (reply != null && reply.superseded) {
                        EnterDesktopSuperseded();
                        return;
                    }
                    if (desktopSuperseded) {
                        desktopSuperseded = false;
                        if (supersededBanner != null) supersededBanner.Visible = false;
                    }
                    SetOnlineMembers(reply == null ? null : reply.members);
                }
            } catch (SessionEnded ex) {
                if (session == rosterSession && !IsDisposed) { CloseMember(); status.Text = ex.Message; }
            } catch (Exception) {
                if (session == rosterSession && !IsDisposed) SetOnlineMembers(null);
            }
        }

        async Task ReleaseOnlinePresence(Task previous, string path)
        {
            await previous.ConfigureAwait(false);
            try { await client.Call<object>(path, "account", new { op = "leave_workspace", client_id = rosterClient }).ConfigureAwait(false); }
            catch (Exception) { } // The host expires an unreachable client.
        }

        void ReleaseWorkspace()
        {
            rosterSession++;
            if (membership != null) rosterRequest = ReleaseOnlinePresence(rosterRequest, membership);
        }

        void SetOnlineMembers(Member[] next)
        {
            rosterStatus.Text = next == null ? "Online members unavailable." : next.Length == 0 ? "Nobody online" : "";
            rosterStatus.Visible = rosterStatus.Text.Length > 0;
            rosterCountLabel.Text = next == null ? "" : next.Length.ToString();
            serverOnlineCount.Text = next == null ? "" : next.Length + " online";
            if (next != null) {
                foreach (var m in next) {
                    Member existing;
                    if (directory.TryGetValue(m.member_id, out existing)) {
                        existing.role_id = m.role_id;
                        existing.role_name = m.role_name;
                    }
                    if (currentMember != null && m.member_id == ownMemberId) {
                        currentMember.role_id = m.role_id;
                        currentMember.role_name = m.role_name;
                    }
                }
                UpdateSelfDetails();
            }
            string rosterVisual = (voiceConnected && mediaRoom != null ? mediaRoom.channel_id + ":" + (muted ? 1 : 0) + ":" + (deafened ? 1 : 0) : "0") + "|" +
                String.Join(",", next == null ? new string[0] : next.Select(m => m.member_id + ":" + (MemberIsStreaming(m.member_id) ? 1 : 0) + ":" + GetUserVolume(m.member_id)));
            if (onlineMembers != null && next != null && onlineMembers.Length == next.Length &&
                onlineMembers.Select((m, i) => m.member_id == next[i].member_id && m.display_name == next[i].display_name &&
                m.role_id == next[i].role_id && m.rank == next[i].rank &&
                m.role_name == next[i].role_name && m.avatar_hash == next[i].avatar_hash).All(same => same)) {
                if (rosterVisual != lastRosterVisualSignature) {
                    lastRosterVisualSignature = rosterVisual;
                    onlineTree.Invalidate();
                }
                return;
            }
            lastRosterVisualSignature = rosterVisual;
            onlineMembers = next;
            var collapsed = new HashSet<string>(onlineTree.Nodes.Cast<TreeNode>().Where(n => !n.IsExpanded).Select(n => n.Name));
            onlineTree.BeginUpdate();
            try {
                onlineTree.Nodes.Clear();
                if (next == null) return;
                foreach (var group in next.GroupBy(m => m.role_id.HasValue ? "role-" + m.role_id.Value : "rank-" + m.rank)) {
                    var role = onlineTree.Nodes.Add(group.Key, group.First().role_name + "  ·  " + group.Count());
                    foreach (var m in group) role.Nodes.Add(m.display_name).Tag = m;
                    if (!collapsed.Contains(group.Key)) role.Expand();
                }
            } finally { onlineTree.EndUpdate(); }
        }

        string WatchingOwnersLabel()
        {
            var names = watchedSources
                .Select(t => {
                    string name;
                    return members.TryGetValue(t.member_id, out name) ? name : "Member #" + t.member_id;
                })
                .Distinct()
                .ToArray();
            return String.Join(", ", names);
        }

        void SetStreamFocus(bool showStream)
        {
            if (showStream && player == null) {
                if (streams.Items.Count == 0) return;
                if (streams.CheckedItems.Count == 0) streams.SetItemChecked(0, true);
                var ignored = Act(StartWatch);
                return;
            }
            if (focusStream == showStream) return;
            focusStream = showStream;
            if (!focusStream && theaterMode) { theaterMode = false; rosterOpen = true; ApplyRosterVisibility(); }
            UpdateRoomStage();
            UpdateBreadcrumbs();
        }

        Control BuildVoiceRoom()
        {
            voiceView.Visible = false; voiceView.Padding = Padding.Empty; voiceView.Margin = Padding.Empty; voiceView.Tag = "stage";
            voiceView.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(44)));
            voiceView.RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            // 44px Studio Voice Header (aligned with sidebar server header and right roster header)
            var header = Grid(2, 1); header.Tag = "subbar"; header.Margin = Padding.Empty;
            header.Padding = Dpi.Pad(16, 0, 16, 1);
            header.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            header.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            header.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            header.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Hairline)) e.Graphics.DrawLine(pen, 0, header.Height - 1, header.Width, header.Height - 1);
            };
            var headerLeft = new BufferedFlowPanel {
                Dock = DockStyle.Fill, WrapContents = false, Margin = Padding.Empty, Padding = Padding.Empty, Tag = "subbar"
            };
            voiceHeaderIcon = new BufferedPanel { Size = Dpi.Sz(16, 16), Margin = Dpi.Pad(0, 14, 8, 13), Tag = "subbar" };
            voiceHeaderIcon.Paint += (s, e) => {
                if (palette == null) return;
                e.Graphics.Clear(palette.Canvas);
                StudioIcons.Draw(e.Graphics, "speaker", new Rectangle(0, 0, voiceHeaderIcon.Width, voiceHeaderIcon.Height), voiceConnected ? palette.Voice : palette.Muted, Dpi.Sf(1.75f));
            };
            roomTitle.Font = fontTitle; roomTitle.AutoSize = true; roomTitle.Margin = Dpi.Pad(0, 11, 8, 10);
            roomTitle.AccessibleName = "Voice channel";
            var headerSep = new BufferedPanel { Size = Dpi.Sz(1, 13), Margin = Dpi.Pad(0, 15, 8, 15), Tag = "hairline" };
            roomCount.Font = fontSmall; roomCount.Tag = "muted"; roomCount.Margin = Dpi.Pad(0, 13, 8, 11);
            headerLeft.Controls.Add(voiceHeaderIcon);
            headerLeft.Controls.Add(roomTitle);
            headerLeft.Controls.Add(headerSep);
            headerLeft.Controls.Add(roomCount);
            header.Controls.Add(headerLeft, 0, 0);

            // Segmented Grid | Stream Studio Switcher
            viewSegmented = new BufferedPanel { AutoSize = false, Height = Dpi.S(30), Margin = Dpi.Pad(0, 7, 0, 6), Tag = "segmented" };
            viewSegmented.Paint += (s, e) => {
                if (palette == null) return;
                e.Graphics.Clear(palette.Canvas); e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                using (var path = Rounded(new Rectangle(0, 0, viewSegmented.Width - 1, viewSegmented.Height - 1), Dpi.S(12)))
                using (var fill = new SolidBrush(Palette.Mix(palette.Canvas, palette.Text, .035)))
                using (var pen = new Pen(palette.Hairline)) {
                    g_FillDraw(e.Graphics, path, fill, pen);
                }
            };
            gridViewBtn = new SegmentedTabButton("Grid") { Selected = true, AccessibleName = "Grid view" };
            streamViewBtn = new SegmentedTabButton("Stream", true) { Selected = false, AccessibleName = "Stream view" };
            gridViewBtn.Fit(fontMetaBold); streamViewBtn.Fit(fontMetaBold);
            gridViewBtn.Location = new Point(Dpi.S(3), Dpi.S(3));
            streamViewBtn.Location = new Point(gridViewBtn.Right + Dpi.S(2), Dpi.S(3));
            viewSegmented.Width = streamViewBtn.Right + Dpi.S(3);
            gridViewBtn.Click += (s, e) => SetStreamFocus(false);
            streamViewBtn.Click += (s, e) => SetStreamFocus(true);
            viewSegmented.Controls.Add(gridViewBtn);
            viewSegmented.Controls.Add(streamViewBtn);
            header.Controls.Add(viewSegmented, 1, 0);
            voiceView.Controls.Add(header, 0, 0);

            // Stage Body (deterministic 3-row grid: Main stage / Stream strip / Telemetry footer)
            var body = Grid(1, 3); body.Margin = Padding.Empty; body.Padding = Dpi.Pad(16, 14, 16, 14); body.Tag = "stage";
            body.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            body.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            body.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            body.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            stageMainHost = new BufferedPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, Tag = "stage" };
            stageStripHost = new BufferedPanel { Dock = DockStyle.Top, Height = Dpi.S(98), Margin = Padding.Empty, Visible = false, Tag = "stage" };

            // Stream Focus Hero Container
            streamHero = new BufferedPanel { Dock = DockStyle.Fill, Margin = Padding.Empty, Padding = new Padding(1), Visible = false, Tag = "stream-hero" };
            streamHero.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(palette.Line)) e.Graphics.DrawRectangle(pen, 0, 0, streamHero.Width - 1, streamHero.Height - 1);
            };
            streamHeroTop = new BufferedPanel { Height = Dpi.S(24), Tag = "stream-bar" };
            streamHeroTop.Paint += (s, e) => {
                if (palette == null) return;
                var g = e.Graphics; g.Clear(streamHeroTop.BackColor); g.SmoothingMode = SmoothingMode.AntiAlias;
                string tally, spec;
                Rectangle pill, sp;
                StreamBadges(out tally, out spec, out pill, out sp);
                var tFlags = TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine;
                using (var pp = Rounded(pill, Dpi.S(10)))
                using (var pf = new SolidBrush(palette.IsDark ? Color.FromArgb(13, 14, 17) : palette.Bar))
                using (var pb = new Pen(palette.Line)) g_FillDraw(g, pp, pf, pb);
                int dotD = Dpi.S(6);
                using (var dot = new SolidBrush(palette.Stream)) g.FillEllipse(dot, pill.X + Dpi.S(8), pill.Y + (pill.Height - dotD) / 2, dotD, dotD);
                TextRenderer.DrawText(g, tally, fontSection, new Rectangle(pill.X + Dpi.S(19), pill.Y, pill.Width - Dpi.S(24), pill.Height), palette.Text, tFlags | TextFormatFlags.EndEllipsis);

                if (spec.Length > 0) {
                    using (var spp = Rounded(sp, Dpi.S(10)))
                    using (var spf = new SolidBrush(palette.IsDark ? Color.FromArgb(13, 14, 17) : palette.Bar))
                    using (var spb = new Pen(palette.Hairline)) g_FillDraw(g, spp, spf, spb);
                    TextRenderer.DrawText(g, spec, fontSection, sp, palette.TextSecondary, tFlags | TextFormatFlags.HorizontalCenter);
                }
            };

            // Collapsible Multi-Stream Picker Drawer (keeps 2-stream selection intact without visual clutter)
            streamPickerBar = new BufferedPanel { AutoSize = false, Padding = Dpi.Pad(10, 6, 10, 6), Visible = false, Tag = "stream-bar" };
            var pickerRow = Grid(2, 1); pickerRow.Tag = "stream-bar"; pickerRow.AutoSize = true; pickerRow.Dock = DockStyle.Top;
            pickerRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            pickerRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            streams.Visible = true; streams.Dock = DockStyle.Top;
            watch.Margin = Dpi.Pad(8, 2, 0, 2); watch.Anchor = AnchorStyles.Top | AnchorStyles.Right;
            pickerRow.Controls.Add(streams, 0, 0);
            pickerRow.Controls.Add(watch, 1, 0);
            streamPickerBar.Controls.Add(pickerRow);

            // Bottom Theater Control Bar (Game audio toggle + volume + Theater + Stop watching)
            streamHeroBar = new BufferedPanel { Tag = "stream-bar", AccessibleName = "Stream controls" };
            streamHeroBar.Paint += (s, e) => {
                if (palette == null || streamHeroBar.Width < 8) return;
                using (var path = Rounded(new Rectangle(0, 0, streamHeroBar.Width - 1, streamHeroBar.Height - 1), Dpi.S(12)))
                using (var pen = new Pen(palette.Line)) e.Graphics.DrawPath(pen, path);
            };
            streamAudioGroup = StreamControlGroup();
            streamGameAudioBtn = new ChromeButton("Game audio", "speaker") { AccessibleName = "Toggle game audio" };
            streamGameAudioBtn.FitWidth(fontMetaBold);
            streamGameAudioBtn.Click += (s, e) => {
                if (gameFocus.Items.Count <= 1) return;
                gameFocus.SelectedIndex = gameFocus.SelectedIndex == 0 ? 1 : 0;
                SyncStreamAudioControls();
            };
            gameFocus.Width = Dpi.S(138); gameFocus.Dock = DockStyle.None; gameFocus.Margin = Dpi.Pad(0, 0, 6, 0);
            streamVolSlider = new GainSlider { Minimum = 0, Maximum = 100, Value = 100, Width = Dpi.S(78), Height = Dpi.S(26), Dock = DockStyle.None, Margin = Dpi.Pad(2, 0, 4, 0), AccessibleName = "Stream game volume" };
            streamVolLabel = LabelFor("100%"); streamVolLabel.Font = fontMicroBold; streamVolLabel.Tag = "secondary";
            streamVolLabel.Margin = Dpi.Pad(0, 5, 6, 0);
            streamVolSlider.ValueChanged += (s, e) => {
                streamVolLabel.Text = streamVolSlider.Value + "%";
                if (syncingStreamVol) return;
                voicePrefs.GameVolume = streamVolSlider.Value;
                SendVolumes();
                QueueVoiceSave();
            };
            streamAudioGroup.Controls.AddRange(new Control[] { streamGameAudioBtn, gameFocus, streamVolSlider, streamVolLabel });
            streamActionGroup = StreamControlGroup();
            streamSwitchBtn = new ChromeButton("Streams", "screen") { AccessibleName = "Select streams", Visible = false };
            streamSwitchBtn.FitWidth(fontMetaBold);
            streamSwitchBtn.Click += (s, e) => {
                streamPickerBar.Visible = !streamPickerBar.Visible;
                streamSwitchBtn.Active = streamPickerBar.Visible;
                streamSwitchBtn.Invalidate();
                LayoutStreamOverlay();
            };
            theaterBtn = new ChromeButton("Theater", "theater") { AccessibleName = "Toggle theater mode", AccentActive = true };
            theaterBtn.FitWidth(fontMetaBold);
            theaterBtn.Click += (s, e) => ToggleTheater();
            stopWatch.Margin = Padding.Empty;
            var stopChrome = stopWatch as ChromeButton;
            if (stopChrome != null) stopChrome.FitWidth(fontMetaBold);
            streamActionGroup.Controls.AddRange(new Control[] { streamSwitchBtn, theaterBtn, stopWatch });
            streamHeroBar.Controls.AddRange(new Control[] { streamAudioGroup, streamActionGroup });
            streamHero.Controls.AddRange(new Control[] { streamHeroTop, streamPickerBar, streamHeroBar, playbackStage });
            streamHero.SizeChanged += (s, e) => LayoutStreamOverlay();

            // Subtle Studio Telemetry Footer Bar (Grid View)
            voiceFooterBar = new BufferedPanel { Dock = DockStyle.Bottom, Height = Dpi.S(32), Margin = Dpi.Pad(0, 10, 0, 0), Tag = "stage" };
            voiceFooterBar.Paint += (s, e) => {
                if (palette == null || voiceFooterBar.Width < Dpi.S(40)) return;
                var g = e.Graphics; g.Clear(palette.Canvas); g.SmoothingMode = SmoothingMode.AntiAlias;
                var rect = new Rectangle(0, 0, voiceFooterBar.Width - 1, voiceFooterBar.Height - 1);
                using (var path = Rounded(rect, Dpi.S(14)))
                using (var fill = new SolidBrush(Palette.Mix(palette.Canvas, palette.Text, .024)))
                using (var pen = new Pen(palette.Hairline)) g_FillDraw(g, path, fill, pen);

                var flags = TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine;
                int x = Dpi.S(12), h = voiceFooterBar.Height;
                string roomLabel = mediaRoom == null ? "" : mediaRoom.name;
                if (roomLabel.Length > 0) {
                    int rw = TextRenderer.MeasureText(g, roomLabel, fontMetaBold, new Size(Dpi.S(200), h), flags).Width;
                    TextRenderer.DrawText(g, roomLabel, fontMetaBold, new Rectangle(x, 0, rw + Dpi.S(2), h), palette.TextSecondary, flags);
                    x += rw + Dpi.S(6);
                }
                string detail = !String.IsNullOrEmpty(playbackStatus.Text) ? playbackStatus.Text
                    : !String.IsNullOrEmpty(mediaStatus.Text) ? mediaStatus.Text
                    : playbackReady ? (deafened ? "Deafened" : microphone == null ? "Listening · Opus 48 kHz" : muted ? "Mic muted · Opus 48 kHz" : "Voice connected · Opus 48 kHz")
                    : "Connecting voice…";
                if (echoCancellation && !detail.Contains("Echo")) detail += "  ·  Echo cancellation on";
                string rightText = streams.Items.Count == 0 ? "No streams live"
                    : streams.Items.Count == 1 ? "1 stream live"
                    : streams.Items.Count + " streams live";
                int rightW = TextRenderer.MeasureText(g, rightText, fontMeta, new Size(Dpi.S(160), h), flags).Width + Dpi.S(14);
                string leftText = (roomLabel.Length > 0 ? "· " : "") + detail;
                TextRenderer.DrawText(g, leftText, fontMeta, new Rectangle(x, 0, Math.Max(1, voiceFooterBar.Width - x - rightW - Dpi.S(10)), h), palette.Muted, flags | TextFormatFlags.EndEllipsis);
                TextRenderer.DrawText(g, rightText, fontMeta, new Rectangle(voiceFooterBar.Width - rightW - Dpi.S(10), 0, rightW, h), palette.Muted, flags | TextFormatFlags.Right);
            };

            voiceFooterBar.Dock = DockStyle.Top;
            stageMainHost.Controls.Add(streamHero);
            stageMainHost.Controls.Add(tiles);
            body.Controls.Add(stageMainHost, 0, 0);
            body.Controls.Add(stageStripHost, 0, 1);
            body.Controls.Add(voiceFooterBar, 0, 2);
            voiceView.Controls.Add(body, 0, 1);

            foreach (var l in new[] { playbackStatus, mediaStatus }) {
                l.TextChanged += (s, e) => { if (voiceFooterBar != null) voiceFooterBar.Invalidate(); };
            }
            streams.ItemCheck += (s, e) => {
                if (settingStreams) return;
                bool adding = e.NewValue == CheckState.Checked;
                if (adding && streams.CheckedItems.Count >= 2) { e.NewValue = CheckState.Unchecked; return; }
                watch.Enabled = !busy && (adding || streams.CheckedItems.Count > 1);
            };
            watch.Click += async (s, e) => await Act(StartWatch);
            stopWatch.Click += (s, e) => { StopPlayer(); playbackStatus.Text = ""; UpdateRoomStage(); };
            tiles.Resize += (s, e) => CenterTiles();
            return voiceView;
        }

        static void g_FillDraw(Graphics g, GraphicsPath path, Brush fill, Pen pen)
        {
            g.FillPath(fill, path);
            g.DrawPath(pen, path);
        }

        static FlowLayoutPanel StreamControlGroup()
        {
            return new BufferedFlowPanel { Margin = Padding.Empty, Padding = Padding.Empty, Tag = "stream-bar" };
        }
        void StreamBadges(out string tally, out string spec, out Rectangle left, out Rectangle right)
        {
            string owner = WatchingOwnersLabel();
            tally = owner.Length == 0 ? "LIVE" : "LIVE · " + owner + (watchedSources.Length == 1 ? "’s stream" : "");
            spec = watchedSources.Length > 1 ? watchedSources.Length + " streams" :
                watchedSources.Length == 1 ? watchedSources[0].VideoSpec : "";
            if (spec.Length > 0 && streamWatchStartedUtc != DateTime.MinValue) {
                var elapsed = DateTime.UtcNow - streamWatchStartedUtc;
                if (elapsed.TotalSeconds >= 0) {
                    spec += " · " + ((int)elapsed.TotalMinutes).ToString("00") + ":" + elapsed.Seconds.ToString("00");
                }
            }
            int w = streamHeroTop.Width;
            int bh = Dpi.S(22);
            int rightW = spec.Length == 0 ? 0 : Math.Min(w / 2, TextRenderer.MeasureText(spec, fontSection).Width + Dpi.S(14));
            int leftW = Math.Min(Math.Max(1, w - rightW - Dpi.S(8)), TextRenderer.MeasureText(tally, fontSection).Width + Dpi.S(22));
            left = new Rectangle(0, 0, leftW, bh);
            right = new Rectangle(w - rightW - 1, 0, rightW, bh);
        }
        void LayoutStreamOverlay()
        {
            if (streamHeroBar == null || palette == null || !streamHero.Visible) return;
            int pad = Dpi.S(11);
            int width = Math.Max(Dpi.S(12), streamHero.ClientSize.Width - pad * 2);
            streamHeroTop.SetBounds(pad, pad, width, Dpi.S(24));
            string tally, spec;
            Rectangle left, right;
            StreamBadges(out tally, out spec, out left, out right);
            using (var shape = Rounded(left, Math.Min(Dpi.S(10), left.Width))) {
                if (right.Width > 0) using (var badge = Rounded(right, Math.Min(Dpi.S(10), right.Width))) shape.AddPath(badge, false);
                streamHeroTop.Region = new Region(shape);
            }
            int barPadX = Dpi.S(9), barPadY = Dpi.S(7);
            int inner = Math.Max(1, width - barPadX * 2);
            var audio = streamAudioGroup.GetPreferredSize(new Size(inner, 0));
            var actions = streamActionGroup.GetPreferredSize(new Size(inner, 0));
            bool stacked = audio.Width > 0 && audio.Width + actions.Width + Dpi.S(10) > inner;
            int height = barPadY * 2 + (stacked ? audio.Height + Dpi.S(5) + actions.Height : Math.Max(audio.Height, actions.Height));
            streamHeroBar.SetBounds(pad, Math.Max(0, streamHero.Height - pad - height), width, height);
            streamAudioGroup.SetBounds(barPadX, barPadY, Math.Min(inner, audio.Width), audio.Height);
            streamActionGroup.SetBounds(Math.Max(barPadX, width - barPadX - actions.Width), stacked ? barPadY + Dpi.S(5) + audio.Height : barPadY,
                Math.Min(inner, actions.Width), actions.Height);
            using (var shape = Rounded(new Rectangle(0, 0, width, height), Dpi.S(12))) streamHeroBar.Region = new Region(shape);
            if (streamPickerBar.Visible) {
                int h = Math.Min(streams.Height + Dpi.S(16), Math.Max(Dpi.S(35), streamHeroBar.Top - Dpi.S(40)));
                streamPickerBar.SetBounds(pad, Math.Max(Dpi.S(35), streamHeroBar.Top - h - Dpi.S(4)), width, h);
            }
        }

        void SyncStreamAudioControls()
        {
            if (streamGameAudioBtn == null || streamVolSlider == null) return;
            syncingStreamVol = true;
            try {
                int vol = Math.Max(0, Math.Min(100, voicePrefs.GameVolume));
                streamVolSlider.Value = vol;
                streamVolLabel.Text = vol + "%";
            } finally { syncingStreamVol = false; }

            bool hasGameAudio = gameFocus.Items.Count > 1;
            bool hearingGame = hasGameAudio && gameFocus.SelectedIndex > 0;
            streamGameAudioBtn.Visible = hasGameAudio;
            streamGameAudioBtn.Text = hearingGame ? "Mute game" : "Listen to game";
            streamGameAudioBtn.IconName = hearingGame ? "speaker" : "speaker-off";
            streamGameAudioBtn.Active = hearingGame;
            streamGameAudioBtn.AccentActive = true;
            streamGameAudioBtn.AccessibleName = streamGameAudioBtn.Text;
            streamGameAudioBtn.FitWidth(fontMetaBold);
            streamGameAudioBtn.Invalidate();
            gameFocus.Visible = gameFocus.Items.Count > 2;
            streamVolSlider.Visible = streamVolLabel.Visible = hasGameAudio;
            LayoutStreamOverlay();
            streamVolSlider.Invalidate();
        }

        string PlaybackWindowArgument()
        {
            var handle = playbackStage.Handle;
            using (var process = Process.GetCurrentProcess()) {
                if (!SetProp(handle, "Noise.PlaybackHost", new IntPtr(process.Id)))
                    throw new System.IO.IOException("Windows could not prepare the stream playback area.");
            }
            return handle.ToInt64().ToString(System.Globalization.CultureInfo.InvariantCulture);
        }

        List<Member> VoiceParticipants()
        {
            var present = roomMembers.ToList();
            if (voiceConnected && currentMember != null && !present.Any(m => m.member_id == ownMemberId)) present.Add(currentMember);
            return present;
        }

        void UpdateRoomStage()
        {
            roomTitle.Text = mediaRoom == null ? "" : mediaRoom.name;
            var present = VoiceParticipants();
            bool hasPlayer = player != null;
            if (!hasPlayer) focusStream = false;
            bool inStreamFocus = hasPlayer && focusStream;

            if (inStreamFocus) {
                string owners = WatchingOwnersLabel();
                roomCount.Text = (String.IsNullOrEmpty(owners) ? "Watching stream" : "Watching " + owners)
                    + " · " + (present.Count == 0 ? "Nobody in room" : present.Count + " in room");
            } else {
                roomCount.Text = present.Count == 0 ? "Nobody in room"
                    : present.Count + " in room" + (playbackReady ? " · 48 kHz Opus" : "");
            }

            if (voiceHeaderIcon != null) voiceHeaderIcon.Invalidate();
            if (gridViewBtn != null && streamViewBtn != null) {
                gridViewBtn.Selected = !inStreamFocus;
                streamViewBtn.Selected = inStreamFocus;
                streamViewBtn.Enabled = !busy && (hasPlayer || streams.Items.Count > 0);
                streamViewBtn.ShowDot = hasPlayer || streams.Items.Count > 0;
                gridViewBtn.Invalidate();
                streamViewBtn.Invalidate();
            }

            bool resized = inStreamFocus != compactTiles;
            compactTiles = inStreamFocus;

            if (streamHero != null) streamHero.Visible = inStreamFocus;
            if (stageStripHost != null) stageStripHost.Visible = inStreamFocus;
            if (voiceFooterBar != null) { voiceFooterBar.Visible = !inStreamFocus; voiceFooterBar.Invalidate(); }
            if (streamSwitchBtn != null) {
                streamSwitchBtn.Visible = inStreamFocus && streams.Items.Count > 1;
                if (!streamSwitchBtn.Visible && streamPickerBar != null) streamPickerBar.Visible = false;
            }
            if (streamHeroTop != null && inStreamFocus) streamHeroTop.Invalidate();
            SyncStreamAudioControls();

            // In Stream focus view, show all room participants in the bottom filmstrip (matches neon-stream.png).
            // In Grid view, show participants plus live stream offer tiles (matches neon-voice.png).
            var sharing = new HashSet<long>(streams.Items.Cast<Track>().Select(t => t.member_id));
            var people = present.OrderByDescending(m => sharing.Contains(m.member_id)).ToList();
            var offers = inStreamFocus ? new Track[0] : streams.Items.Cast<Track>().ToArray();
            tiles.Visible = people.Count + offers.Length > 0;

            bool sameSet = !resized && tiles.Controls.Count == people.Count + offers.Length && people.Select((m, i) => {
                var prior = tiles.Controls[i].Tag as Member;
                return prior != null && prior.member_id == m.member_id && prior.avatar_hash == m.avatar_hash && tiles.Controls[i].AccessibleName == m.display_name;
            }).All(same => same) && offers.Select((t, i) => {
                var prior = tiles.Controls[people.Count + i].Tag as Track;
                return prior != null && prior.Matches(t) && prior.Label == t.Label;
            }).All(same => same);

            string stageVisual = (inStreamFocus ? "1" : "0") + "|" + (muted ? "1" : "0") + "|" + (deafened ? "1" : "0") + "|" +
                (microphone == null ? "0" : "1") + "|" + (playbackReady ? "1" : "0") + "|" +
                String.Join(",", people.Select(m => m.member_id + ":" + (sharing.Contains(m.member_id) ? 1 : 0) + ":" + GetUserVolume(m.member_id)));

            if (sameSet) {
                PlacePlayback(inStreamFocus);
                if (stageVisual != lastStageSignature) {
                    lastStageSignature = stageVisual;
                    tiles.Invalidate(true);
                }
                return;
            }
            lastStageSignature = stageVisual;

            tiles.SuspendLayout();
            try {
                tiles.WrapContents = !inStreamFocus;
                var targetHost = inStreamFocus ? stageStripHost : stageMainHost;
                if (targetHost != null && tiles.Parent != targetHost) targetHost.Controls.Add(tiles);
                tiles.Dock = DockStyle.Fill;
                if (inStreamFocus && stageStripHost != null) stageStripHost.Height = Dpi.S(98);
                // The decoder owns a child HWND of this panel. Keep that panel alive when rebuilding tiles.
                if (playbackStage.Parent != streamHero) streamHero.Controls.Add(playbackStage);
                while (tiles.Controls.Count > 0) tiles.Controls[0].Dispose();
                foreach (var person in people) {
                    var target = person;
                    var tile = new BufferedPanel {
                        Margin = Padding.Empty, Tag = target, Cursor = Cursors.Hand,
                        AccessibleRole = AccessibleRole.Graphic, AccessibleName = target.display_name
                    };
                    tile.Paint += (s, e) => DrawRoomTile(tile, e.Graphics);
                    tile.MouseClick += (s, e) => {
                        if (e.Button == MouseButtons.Left || e.Button == MouseButtons.Right)
                            ShowMemberProfile(target, tile, tile.PointToScreen(e.Location));
                    };
                    voiceTips.SetToolTip(tile, target.display_name + (target.member_id == ownMemberId ? " · View profile" : " · Profile & volume"));
                    tiles.Controls.Add(tile);
                }
                foreach (var source in offers) {
                    var offerSource = source;
                    bool hovered = false;
                    var tile = new BufferedPanel {
                        Margin = Padding.Empty, Tag = offerSource, AccessibleName = offerSource.Label, Cursor = Cursors.Hand
                    };
                    var open = new EntryButton {
                        Text = "Watch", Tag = "primary", LeadingIcon = "play", CompactRadius = true,
                        AutoSize = false, Size = Dpi.Sz(84, 28), Font = fontSmallBold,
                        AccessibleName = "Watch " + offerSource.Label, Cursor = Cursors.Hand
                    };
                    EventHandler launch = async (s, e) => {
                        if (player != null && watchedSources.Any(offerSource.Matches)) {
                            SetStreamFocus(true);
                            return;
                        }
                        await Act(async () => {
                            for (int i = 0; i < streams.Items.Count; i++) streams.SetItemChecked(i, false);
                            int index = Array.FindIndex(streams.Items.Cast<Track>().ToArray(), offerSource.Matches);
                            if (index < 0) return;
                            streams.SetItemChecked(index, true);
                            await StartWatch();
                        });
                    };
                    open.Click += launch;
                    tile.Click += launch;
                    tile.MouseEnter += (s, e) => { hovered = true; tile.Invalidate(); };
                    tile.MouseLeave += (s, e) => { hovered = false; tile.Invalidate(); };
                    tile.Paint += (s, e) => DrawOfferTile(tile, offerSource, e.Graphics, hovered);
                    tile.Controls.Add(open);
                    tile.SizeChanged += (s, e) => {
                        if (playbackStage.Parent == tile) SizeGridPlayback(tile);
                    };
                    if (palette != null) PaintControls(open, palette.Tile);
                    tile.Layout += (s, e) => open.Location = new Point(Math.Max(Dpi.S(8), tile.ClientSize.Width - open.Width - Dpi.S(12)), Math.Max(Dpi.S(8), tile.ClientSize.Height - open.Height - Dpi.S(10)));
                    tiles.Controls.Add(tile);
                }
                CenterTiles();
                PlacePlayback(inStreamFocus);
            } finally { tiles.ResumeLayout(); }
        }

        void SizeGridPlayback(Control tile)
        {
            playbackStage.Bounds = new Rectangle(Dpi.S(2), Dpi.S(31), Math.Max(1, tile.ClientSize.Width - Dpi.S(4)),
                Math.Max(1, tile.ClientSize.Height - Dpi.S(82)));
        }

        void PlacePlayback(bool streamFocus)
        {
            if (streamHero == null) return;
            Control preview = null;
            if (!streamFocus && player != null && watchedSources.Length == 1) {
                preview = tiles.Controls.Cast<Control>().FirstOrDefault(c =>
                    c.Tag is Track && watchedSources[0].Matches((Track)c.Tag));
            }
            if (preview != null) {
                playbackStage.Dock = DockStyle.None;
                if (playbackStage.Parent != preview) preview.Controls.Add(playbackStage);
                SizeGridPlayback(preview);
                playbackStage.Show();
            } else {
                if (playbackStage.Parent != streamHero) streamHero.Controls.Add(playbackStage);
                // The decoder child is clipped by its host. Keep interactive sibling HWNDs above it.
                playbackStage.SendToBack();
                playbackStage.Dock = DockStyle.Fill;
                playbackStage.Visible = streamFocus;
            }
        }

        void CenterTiles()
        {
            if (tiles.Controls.Count == 0 || tiles.ClientSize.Width < Dpi.S(40)) return;
            int pad10 = Dpi.S(10);
            tiles.Padding = compactTiles ? new Padding(0, pad10, 0, 0) : new Padding(0, 0, 0, pad10);
            int count = tiles.Controls.Count;
            int gap = Dpi.S(compactTiles ? 10 : 12);
            if (compactTiles) {
                int availW = Math.Max(1, tiles.ClientSize.Width);
                int w = Math.Max(Dpi.S(140), (availW - gap * (count - 1)) / count);
                int h = Math.Max(Dpi.S(68), tiles.ClientSize.Height - pad10);
                for (int i = 0; i < count; i++) {
                    var c = tiles.Controls[i];
                    c.Margin = new Padding(0, 0, i < count - 1 ? gap : 0, 0);
                    c.Size = new Size(w, h);
                }
                return;
            }
            int columns = count == 1 ? 1 : (tiles.ClientSize.Width >= Dpi.S(380) ? 2 : 1);
            int rows = (count + columns - 1) / columns;
            int minRowH = Dpi.S(160);
            int neededH = rows * minRowH + (rows - 1) * gap;
            int availW2 = Math.Max(1, tiles.ClientSize.Width - (neededH > tiles.ClientSize.Height - pad10 ? SystemInformation.VerticalScrollBarWidth : 0));
            int availH2 = Math.Max(1, tiles.ClientSize.Height - pad10);
            int tileW = Math.Max(Dpi.S(120), (availW2 - gap * (columns - 1)) / columns);
            int tileH = Math.Max(minRowH, (availH2 - gap * (rows - 1)) / rows);
            for (int i = 0; i < count; i++) {
                var c = tiles.Controls[i];
                bool lastCol = (i % columns) == columns - 1;
                bool lastRow = (i / columns) == rows - 1;
                c.Margin = new Padding(0, 0, lastCol ? 0 : gap, lastRow ? 0 : gap);
                c.Size = new Size(tileW, tileH);
            }
        }

        void DrawRoomTile(Control tile, Graphics g)
        {
            if (palette == null || tile.Width < Dpi.S(24) || tile.Height < Dpi.S(24)) return;
            var person = tile.Tag as Member;
            if (person == null) return;
            g.Clear(palette.Canvas); g.SmoothingMode = SmoothingMode.AntiAlias;

            bool isSelf = person.member_id == ownMemberId;
            bool isMuted = isSelf && (muted || deafened);
            bool isStreaming = MemberIsStreaming(person.member_id);
            int userVol = isSelf ? 100 : GetUserVolume(person.member_id);
            bool localMuted = !isSelf && userVol == 0;
            string role = FormatRoleLabel(person);
            var cardRect = new Rectangle(0, 0, tile.Width - 1, tile.Height - 1);

            if (compactTiles) {
                // Horizontal Strip Tile (Stream Focus Filmstrip)
                Color tileFill = isStreaming ? Palette.Mix(palette.Tile, palette.Voice, .05) : palette.Tile;
                Color border = isStreaming ? Palette.Mix(palette.Tile, palette.Voice, .45) : palette.Hairline;
                using (var card = Rounded(cardRect, Dpi.S(20)))
                using (var fill = new SolidBrush(tileFill))
                using (var line = new Pen(border)) g_FillDraw(g, card, fill, line);

                int ringD = Dpi.S(46), avD = Dpi.S(40), padAv = (ringD - avD) / 2;
                int ringX = Dpi.S(12), ringY = (tile.Height - ringD) / 2;
                using (var rb = new SolidBrush(Color.FromArgb(46, 0, 0, 0))) g.FillEllipse(rb, ringX, ringY, ringD, ringD);
                using (var rp = new Pen(isStreaming ? palette.Voice : Palette.Mix(tileFill, palette.Text, .10), Dpi.Sf(2f)))
                    g.DrawEllipse(rp, ringX, ringY, ringD, ringD);
                DrawAvatar(g, new Rectangle(ringX + padAv, ringY + padAv, avD, avD), person);

                int rightPad = (isMuted || localMuted || isStreaming) ? Dpi.S(38) : Dpi.S(12);
                int textX = ringX + ringD + Dpi.S(11);
                int textW = Math.Max(1, tile.Width - textX - rightPad);
                var flags = TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis;
                TextRenderer.DrawText(g, person.display_name, fontBodyBold, new Rectangle(textX, tile.Height / 2 - Dpi.S(17), textW, Dpi.S(18)), palette.Text, flags);

                string meta = localMuted ? "Muted for you"
                    : (!isSelf && userVol != 100) ? (isStreaming ? "Sharing · " + userVol + "% vol" : userVol + "% vol")
                    : isStreaming ? "Sharing"
                    : isMuted ? (String.IsNullOrEmpty(role) ? (deafened ? "Deafened" : "Muted") : role + " · " + (deafened ? "Deafened" : "Muted"))
                    : isSelf ? (String.IsNullOrEmpty(role) ? "You" : role + " · You")
                    : !String.IsNullOrEmpty(role) ? role
                    : "In voice";
                Color metaInk = localMuted ? palette.Danger : isStreaming ? palette.Voice : palette.Muted;
                TextRenderer.DrawText(g, meta, fontMicro, new Rectangle(textX, tile.Height / 2 + Dpi.S(2), textW, Dpi.S(16)), metaInk, flags);

                int bd = Dpi.S(24), ic = Dpi.S(14), padIc = (bd - ic) / 2;
                if (isMuted || localMuted) {
                    var badge = new Rectangle(tile.Width - bd - Dpi.S(12), (tile.Height - bd) / 2, bd, bd);
                    using (var bp = Rounded(badge, Dpi.S(10)))
                    using (var bf = new SolidBrush(Palette.Mix(tileFill, palette.Danger, .14)))
                    using (var bb = new Pen(Palette.Mix(tileFill, palette.Danger, .28))) g_FillDraw(g, bp, bf, bb);
                    StudioIcons.Draw(g, localMuted ? "speaker-off" : "mic-off", new Rectangle(badge.X + padIc, badge.Y + padIc, ic, ic), palette.Danger, Dpi.Sf(1.8f));
                } else if (isStreaming) {
                    var badge = new Rectangle(tile.Width - bd - Dpi.S(12), (tile.Height - bd) / 2, bd, bd);
                    using (var bp = Rounded(badge, Dpi.S(10)))
                    using (var bf = new SolidBrush(Palette.Mix(tileFill, palette.Stream, .16))) g.FillPath(bf, bp);
                    StudioIcons.Draw(g, "screen", new Rectangle(badge.X + padIc, badge.Y + padIc, ic, ic), palette.Stream, Dpi.Sf(1.7f));
                }
                return;
            }

            // Full 2x2 Grid Participant Tile
            Color cardFill = isStreaming ? Palette.Mix(palette.Tile, palette.Voice, .04) : palette.Tile;
            Color cardBorder = isStreaming ? Palette.Mix(palette.Tile, palette.Voice, .42) : palette.Hairline;
            using (var card = Rounded(cardRect, Dpi.S(20))) {
                using (var fill = new SolidBrush(cardFill)) g.FillPath(fill, card);
                // Subtle center radial ambient studio glow
                var clipState = g.Save();
                g.SetClip(card);
                using (var glowPath = new GraphicsPath()) {
                    int gw = Math.Max(Dpi.S(120), tile.Width);
                    int gh = Math.Max(Dpi.S(120), tile.Height);
                    glowPath.AddEllipse((tile.Width - gw) / 2, (int)(tile.Height * .44 - gh / 2.0), gw, gh);
                    using (var pgb = new PathGradientBrush(glowPath)) {
                        pgb.CenterColor = isStreaming
                            ? Color.FromArgb(26, palette.Voice.R, palette.Voice.G, palette.Voice.B)
                            : Color.FromArgb(palette.IsDark ? 10 : 8, palette.Text.R, palette.Text.G, palette.Text.B);
                        pgb.SurroundColors = new[] { Color.FromArgb(0, cardFill) };
                        g.FillPath(pgb, glowPath);
                    }
                }
                // Subtle bottom footer gradient
                int footGradH = Dpi.S(44);
                var footRect = new Rectangle(0, Math.Max(0, tile.Height - footGradH), tile.Width, footGradH);
                using (var fg = new LinearGradientBrush(footRect, Color.FromArgb(0, 11, 13, 16), Color.FromArgb(palette.IsDark ? 150 : 28, 11, 13, 16), 90f))
                    g.FillRectangle(fg, footRect);
                g.Restore(clipState);
                using (var line = new Pen(cardBorder)) g.DrawPath(line, card);
            }

            // Top-right status pill (muted, local-muted, or live)
            if (isMuted || localMuted) {
                int bd = Dpi.S(24), ic = Dpi.S(14), padIc = (bd - ic) / 2;
                var badge = new Rectangle(tile.Width - bd - Dpi.S(12), Dpi.S(10), bd, bd);
                using (var bp = Rounded(badge, Dpi.S(12)))
                using (var bf = new SolidBrush(Palette.Mix(cardFill, palette.Danger, .15)))
                using (var bb = new Pen(Palette.Mix(cardFill, palette.Danger, .30))) g_FillDraw(g, bp, bf, bb);
                StudioIcons.Draw(g, localMuted ? "speaker-off" : "mic-off", new Rectangle(badge.X + padIc, badge.Y + padIc, ic, ic), palette.Danger, Dpi.Sf(1.8f));
            } else if (isStreaming) {
                var badge = new Rectangle(tile.Width - Dpi.S(48), Dpi.S(10), Dpi.S(36), Dpi.S(18));
                using (var bp = Rounded(badge, Dpi.S(8)))
                using (var bf = new SolidBrush(Palette.Mix(cardFill, palette.Stream, .18))) g.FillPath(bf, bp);
                TextRenderer.DrawText(g, "LIVE", fontTag, badge, palette.Stream,
                    TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding);
            }

            // Centered Avatar Ring + DrawAvatar
            int outerD = Math.Min(Dpi.S(86), Math.Max(Dpi.S(52), Math.Min(tile.Width - Dpi.S(40), tile.Height - Dpi.S(66))));
            int ringPad = Dpi.S(5);
            int innerD = outerD - ringPad * 2;
            int ox = (tile.Width - outerD) / 2;
            int oy = Math.Max(Dpi.S(14), (tile.Height - outerD) / 2 - Dpi.S(8));
            if (isStreaming) {
                using (var halo = new SolidBrush(Color.FromArgb(30, palette.Voice.R, palette.Voice.G, palette.Voice.B)))
                    g.FillEllipse(halo, ox - ringPad, oy - ringPad, outerD + ringPad * 2, outerD + ringPad * 2);
            }
            using (var ringBg = new SolidBrush(Color.FromArgb(46, 0, 0, 0))) g.FillEllipse(ringBg, ox, oy, outerD, outerD);
            DrawAvatar(g, new Rectangle(ox + ringPad, oy + ringPad, innerD, innerD), person);
            using (var ringPen = new Pen(isStreaming ? palette.Voice : Palette.Mix(cardFill, palette.Text, .10), Dpi.Sf(2f)))
                g.DrawEllipse(ringPen, ox, oy, outerD, outerD);

            // Bottom Footer: Name + State on left, Role on right
            var tFlags = TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis;
            int roleW = String.IsNullOrEmpty(role) ? 0 : TextRenderer.MeasureText(g, role, fontMicro, new Size(Dpi.S(120), Dpi.S(20)), tFlags).Width + Dpi.S(10);
            int leftMax = Math.Max(Dpi.S(20), tile.Width - Dpi.S(26) - roleW);
            string stateText = localMuted ? "Muted for you"
                : (!isSelf && userVol != 100) ? (isStreaming ? "Sharing · " + userVol + "% vol" : userVol + "% vol")
                : isStreaming ? "Sharing"
                : isMuted ? (deafened ? "Deafened" : "Muted")
                : isSelf ? (microphone == null ? "You · Listening" : "You")
                : "";
            Color stateColor = localMuted ? palette.Danger : isStreaming ? palette.Voice : palette.Muted;
            int stateW = String.IsNullOrEmpty(stateText) ? 0 : TextRenderer.MeasureText(g, stateText, fontMeta, new Size(Dpi.S(150), Dpi.S(20)), tFlags).Width;
            int nameMax = stateW > 0 ? Math.Max(Dpi.S(20), leftMax - stateW - Dpi.S(8)) : leftMax;
            int nameW = Math.Min(nameMax, TextRenderer.MeasureText(g, person.display_name, fontSubTitle, new Size(nameMax, Dpi.S(22)), tFlags).Width);
            int footY = tile.Height - Dpi.S(28);
            int leftX = Dpi.S(13);
            TextRenderer.DrawText(g, person.display_name, fontSubTitle, new Rectangle(leftX, footY, nameW + Dpi.S(2), Dpi.S(20)), palette.Text, tFlags);
            if (stateW > 0) {
                TextRenderer.DrawText(g, stateText, fontMeta, new Rectangle(leftX + nameW + Dpi.S(7), footY + Dpi.S(2), Math.Min(stateW + Dpi.S(2), Math.Max(1, leftMax - nameW - Dpi.S(7))), Dpi.S(18)), stateColor, tFlags);
            }
            if (roleW > 0) {
                TextRenderer.DrawText(g, role, fontMicro, new Rectangle(tile.Width - roleW - Dpi.S(6), footY + Dpi.S(3), roleW - Dpi.S(6), Dpi.S(16)), palette.TextDim, tFlags | TextFormatFlags.Right);
            }
        }

        void DrawOfferTile(Control tile, Track source, Graphics g, bool hovered)
        {
            if (palette == null || tile.Width < Dpi.S(30) || tile.Height < Dpi.S(30)) return;
            Member person;
            if (!directory.TryGetValue(source.member_id, out person))
                person = new Member { member_id = source.member_id, display_name = "Member #" + source.member_id };

            g.Clear(palette.Canvas); g.SmoothingMode = SmoothingMode.AntiAlias;
            var cardRect = new Rectangle(0, 0, tile.Width - 1, tile.Height - 1);
            Color baseBg = palette.IsDark ? Color.FromArgb(20, 23, 29) : Palette.Mix(palette.Canvas, palette.Tile, .65);
            Color border = hovered ? Palette.Mix(baseBg, palette.Accent, .48) : palette.Line;
            bool watchingThis = player != null && watchedSources.Any(source.Matches);

            using (var card = Rounded(cardRect, Dpi.S(20))) {
                var clipState = g.Save();
                g.SetClip(card);
                using (var fill = new SolidBrush(baseBg)) g.FillPath(fill, card);

                // Subtle architectural studio grid (intentional pre-watch backdrop without faking live footage)
                int step = Dpi.S(32), startGrid = Dpi.S(28);
                using (var gridPen = new Pen(Color.FromArgb(palette.IsDark ? 10 : 14, palette.Text))) {
                    for (int gx = startGrid; gx < tile.Width; gx += step) g.DrawLine(gridPen, gx, 0, gx, tile.Height);
                    for (int gy = startGrid; gy < tile.Height; gy += step) g.DrawLine(gridPen, 0, gy, tile.Width, gy);
                }

                // Soft warm ambient glow behind the studio monitor emblem
                using (var glowPath = new GraphicsPath()) {
                    int gw = Math.Max(Dpi.S(140), tile.Width * 3 / 4);
                    int gh = Math.Max(Dpi.S(120), tile.Height * 3 / 4);
                    glowPath.AddEllipse((tile.Width - gw) / 2, (int)(tile.Height * .40 - gh / 2.0), gw, gh);
                    using (var pgb = new PathGradientBrush(glowPath)) {
                        pgb.CenterColor = Color.FromArgb(hovered ? 34 : 22, palette.Stream.R, palette.Stream.G, palette.Stream.B);
                        pgb.SurroundColors = new[] { Color.FromArgb(0, baseBg) };
                        g.FillPath(pgb, glowPath);
                    }
                }

                // Centered studio broadcast emblem (honest pre-watch offer state)
                int emblemSize = Dpi.S(52);
                int ex = (tile.Width - emblemSize) / 2;
                int ey = Math.Max(Dpi.S(34), (tile.Height - emblemSize) / 2 - Dpi.S(18));
                var emblemRect = new Rectangle(ex, ey, emblemSize, emblemSize);
                using (var ep = Rounded(emblemRect, Dpi.S(22)))
                using (var ef = new SolidBrush(Palette.Mix(baseBg, palette.Stream, hovered ? .18 : .12)))
                using (var eb = new Pen(Palette.Mix(baseBg, palette.Stream, hovered ? .45 : .28))) g_FillDraw(g, ep, ef, eb);
                int ic = Dpi.S(26), icPad = (emblemSize - ic) / 2;
                StudioIcons.Draw(g, "screen", new Rectangle(ex + icPad, ey + icPad, ic, ic), palette.Stream, Dpi.Sf(1.7f));

                string centerHint = watchingThis ? "Active in Stream view" : "Screen share live";
                TextRenderer.DrawText(g, centerHint, fontMeta,
                    new Rectangle(Dpi.S(12), ey + emblemSize + Dpi.S(8), Math.Max(1, tile.Width - Dpi.S(24)), Dpi.S(18)), palette.TextSecondary,
                    TextFormatFlags.HorizontalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.NoPadding | TextFormatFlags.EndEllipsis);

                // Bottom dark gradient footer strip
                int footH = Dpi.S(54);
                var footRect = new Rectangle(0, Math.Max(0, tile.Height - footH), tile.Width, footH);
                using (var fg = new LinearGradientBrush(footRect, Color.FromArgb(0, 10, 12, 16), Color.FromArgb(palette.IsDark ? 235 : 40, 10, 12, 16), 90f))
                    g.FillRectangle(fg, footRect);

                g.Restore(clipState);
                using (var line = new Pen(border)) g.DrawPath(line, card);
            }

            // Top-left LIVE tally pill
            var tFlags = TextFormatFlags.VerticalCenter | TextFormatFlags.NoPadding | TextFormatFlags.NoPrefix | TextFormatFlags.SingleLine;
            int pillH = Dpi.S(22), m10 = Dpi.S(10), dotD = Dpi.S(6);
            var tallyRect = new Rectangle(m10, m10, Dpi.S(56), pillH);
            using (var tp = Rounded(tallyRect, Dpi.S(10)))
            using (var tf = new SolidBrush(palette.IsDark ? Color.FromArgb(205, 13, 14, 17) : palette.Bar))
            using (var tb = new Pen(palette.Line)) g_FillDraw(g, tp, tf, tb);
            using (var dot = new SolidBrush(palette.Stream)) g.FillEllipse(dot, tallyRect.X + Dpi.S(8), tallyRect.Y + (pillH - dotD) / 2, dotD, dotD);
            TextRenderer.DrawText(g, "LIVE", fontSection, new Rectangle(tallyRect.X + Dpi.S(18), tallyRect.Y, Dpi.S(34), tallyRect.Height), palette.Text, tFlags);

            // Top-right real codec / audio spec pill
            string spec = source.VideoSpec + (source.game_audio_track.HasValue ? " · Audio" : "");
            int specW = TextRenderer.MeasureText(g, spec, fontSection, new Size(Dpi.S(140), pillH), tFlags).Width + Dpi.S(14);
            var specRect = new Rectangle(tile.Width - specW - m10, m10, specW, pillH);
            using (var sp = Rounded(specRect, Dpi.S(10)))
            using (var sf = new SolidBrush(palette.IsDark ? Color.FromArgb(185, 13, 14, 17) : palette.Bar))
            using (var sb = new Pen(palette.Hairline)) g_FillDraw(g, sp, sf, sb);
            TextRenderer.DrawText(g, spec, fontSection, specRect, palette.TextSecondary, tFlags | TextFormatFlags.HorizontalCenter);

            // Bottom-left streamer avatar + title + subtitle
            int avD = Dpi.S(24);
            int avX = Dpi.S(12), avY = tile.Height - Dpi.S(36);
            DrawAvatar(g, new Rectangle(avX, avY, avD, avD), person);
            int infoX = avX + Dpi.S(32);
            int infoW = Math.Max(1, tile.Width - infoX - Dpi.S(96));
            string title = person.display_name + "'s stream";
            string sub = (mediaRoom == null ? "Live" : "Live in " + mediaRoom.name) + (source.game_audio_track.HasValue ? " · Audio" : "");
            TextRenderer.DrawText(g, title, fontBodyBold, new Rectangle(infoX, tile.Height - Dpi.S(40), infoW, Dpi.S(18)), palette.Text, tFlags | TextFormatFlags.EndEllipsis);
            TextRenderer.DrawText(g, sub, fontMicro, new Rectangle(infoX, tile.Height - Dpi.S(23), infoW, Dpi.S(15)), palette.TextSecondary, tFlags | TextFormatFlags.EndEllipsis);
        }

        void CloseMemberProfile()
        {
            if (memberProfilePopover != null && !memberProfilePopover.IsDisposed) memberProfilePopover.Close();
        }

        Member ResolveMemberProfile(Member person)
        {
            if (person == null) return null;
            Member full;
            if (directory.TryGetValue(person.member_id, out full)) return full;
            return person;
        }

        PopoverForm BuildMemberProfilePopover(Member raw)
        {
            var person = ResolveMemberProfile(raw);
            var d = new PopoverForm(this) { Text = person.display_name, Font = Font };
            int colW = Dpi.S(264);
            var box = Stack();
            box.Dock = DockStyle.None;
            box.Location = new Point(Dpi.S(14), Dpi.S(10));
            box.MinimumSize = new Size(colW, 0);
            box.MaximumSize = new Size(colW, 0);

            bool isSelf = person.member_id == ownMemberId;
            bool isOnline = (onlineMembers != null && onlineMembers.Any(m => m.member_id == person.member_id)) || isSelf;
            bool inVoice = voiceConnected && mediaRoom != null && VoiceParticipants().Any(v => v.member_id == person.member_id);
            bool streaming = inVoice && MemberIsStreaming(person.member_id);

            // Header: 48px avatar + name + status
            var head = new BufferedTablePanel { ColumnCount = 2, RowCount = 1, AutoSize = true, Dock = DockStyle.Top, Margin = Dpi.Pad(0, 2, 0, 8) };
            head.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, Dpi.S(58)));
            head.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            var avatar = new BufferedPanel { Size = Dpi.Sz(48, 48), Margin = Dpi.Pad(0, 0, 10, 0) };
            avatar.Paint += (s, e) => {
                if (palette == null) return;
                e.Graphics.Clear(avatar.BackColor);
                e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                int av = Dpi.S(46);
                DrawAvatar(e.Graphics, new Rectangle(0, 0, av, av), person);
                if (isOnline) {
                    int cut = Dpi.S(14), dot = Dpi.S(10);
                    using (var cutout = new SolidBrush(avatar.BackColor)) e.Graphics.FillEllipse(cutout, av - cut + Dpi.S(2), av - cut + Dpi.S(2), cut, cut);
                    using (var fill = new SolidBrush(palette.Voice)) e.Graphics.FillEllipse(fill, av - cut + Dpi.S(4), av - cut + Dpi.S(4), dot, dot);
                }
            };
            var meta = Stack();
            meta.Margin = Dpi.Pad(0, 3, 0, 0);
            var name = LabelFor(person.display_name + (isSelf ? " (You)" : ""));
            name.Font = fontTitle; name.AutoEllipsis = true; name.MaximumSize = new Size(colW - Dpi.S(60), 0);
            name.Margin = Padding.Empty;
            string statusLine = inVoice
                ? (streaming ? "In " + mediaRoom.name + " · Live" : "In " + mediaRoom.name)
                : isOnline ? "Online" : "Offline";
            var sub = LabelFor(statusLine);
            sub.Font = fontSmall; sub.Tag = inVoice || isOnline ? "secondary" : "muted";
            sub.Margin = Dpi.Pad(0, 2, 0, 0);
            Append(meta, name);
            Append(meta, sub);
            head.Controls.Add(avatar, 0, 0);
            head.Controls.Add(meta, 1, 0);
            Append(box, head);

            // Role badges
            var chips = new List<string>();
            if (person.rank == "owner") chips.Add("Owner");
            else if (person.rank == "moderator") chips.Add("Moderator");
            if (person.roles != null && person.roles.Length > 0) {
                foreach (var r in person.roles) if (!String.IsNullOrWhiteSpace(r) && !chips.Contains(r)) chips.Add(r);
            } else if (!String.IsNullOrEmpty(person.role_name) && !String.Equals(person.role_name, "Members", StringComparison.OrdinalIgnoreCase) && !chips.Contains(person.role_name)) {
                chips.Add(person.role_name);
            }
            if (chips.Count == 0) chips.Add("Member");
            if (!person.account && person.rank != "owner") chips.Add("Guest");
            var chipFlow = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = true, Margin = Dpi.Pad(0, 0, 0, 8), MaximumSize = new Size(colW, 0) };
            foreach (var text in chips) {
                var chip = new Label {
                    Text = text, AutoSize = true, Font = fontMicroBold, UseMnemonic = false,
                    Padding = Dpi.Pad(7, 3, 7, 3), Margin = Dpi.Pad(0, 0, 5, 4), Tag = "card"
                };
                chipFlow.Controls.Add(chip);
            }
            Append(box, chipFlow);

            // Bio (About)
            if (!String.IsNullOrWhiteSpace(person.bio)) {
                var aboutLabel = WorkspaceLabel("About", false);
                aboutLabel.Margin = Dpi.Pad(0, 2, 0, 3);
                Append(box, aboutLabel);
                var bioText = new Label {
                    Text = person.bio.Trim(), AutoSize = true, Font = fontSmall, UseMnemonic = false,
                    MaximumSize = new Size(colW, 0), Margin = Dpi.Pad(0, 0, 0, 8), AccessibleName = "Member bio"
                };
                Append(box, bioText);
            }

            // Member since
            if (person.joined_at > 0) {
                var joined = DateTimeOffset.FromUnixTimeSeconds(person.joined_at).ToLocalTime();
                var since = LabelFor("Member since " + joined.ToString("MMM d, yyyy"));
                since.Font = fontMicro; since.Tag = "muted"; since.Margin = Dpi.Pad(0, 0, 0, 8);
                Append(box, since);
            }

            // Divider
            var sep = new BufferedPanel { Height = 1, Dock = DockStyle.Top, Margin = Dpi.Pad(0, 2, 0, 8), Tag = "hairline" };
            Append(box, sep);

            if (isSelf) {
                var edit = ButtonFor("Edit profile");
                edit.Dock = DockStyle.Top; edit.Margin = Padding.Empty;
                edit.Click += (s, e) => { d.Close(); BeginInvoke(new Action(() => OpenSettings("Profile"))); };
                Append(box, edit);
            } else {
                int currentVol = GetUserVolume(person.member_id);
                int remembered = currentVol > 0 ? currentVol : 100;
                var volLabel = WorkspaceLabel("User volume · " + currentVol + "%", false);
                volLabel.Margin = Dpi.Pad(0, 0, 0, 4);
                volLabel.AccessibleName = "User volume label";
                Append(box, volLabel);

                var slider = new GainSlider {
                    Minimum = 0, Maximum = 200, Value = currentVol, SmallChange = 5, LargeChange = 10,
                    Colors = palette, Dock = DockStyle.Top, Margin = Dpi.Pad(0, 0, 0, 8),
                    AccessibleName = "User volume"
                };
                var btnRow = new BufferedTablePanel { ColumnCount = 2, RowCount = 1, AutoSize = true, Dock = DockStyle.Top, Margin = Padding.Empty };
                btnRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 55));
                btnRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 45));
                var muteUser = ButtonFor(currentVol == 0 ? "Unmute" : "Mute");
                muteUser.Dock = DockStyle.Fill; muteUser.Margin = Dpi.Pad(0, 0, 6, 0);
                var resetVol = ButtonFor("Reset 100%");
                resetVol.Dock = DockStyle.Fill; resetVol.Margin = Padding.Empty;
                resetVol.Enabled = currentVol != 100;

                bool syncing = false;
                Action<int> syncUi = v => {
                    volLabel.Text = v == 0 ? "User volume · Muted" : "User volume · " + v + "%";
                    muteUser.Text = v == 0 ? "Unmute" : "Mute";
                    resetVol.Enabled = v != 100;
                };
                slider.ValueChanged += (s, e) => {
                    if (syncing) return;
                    int v = slider.Value;
                    if (v > 0) remembered = v;
                    SetUserVolume(person.member_id, v);
                    syncUi(v);
                };
                muteUser.Click += (s, e) => {
                    syncing = true;
                    try {
                        int next = slider.Value == 0 ? Math.Max(5, remembered) : 0;
                        if (slider.Value > 0) remembered = slider.Value;
                        slider.Value = next;
                        SetUserVolume(person.member_id, next);
                        syncUi(next);
                    } finally { syncing = false; }
                };
                resetVol.Click += (s, e) => {
                    syncing = true;
                    try {
                        remembered = 100;
                        slider.Value = 100;
                        SetUserVolume(person.member_id, 100);
                        syncUi(100);
                    } finally { syncing = false; }
                };
                syncUi(currentVol);
                Append(box, slider);
                btnRow.Controls.Add(muteUser, 0, 0);
                btnRow.Controls.Add(resetVol, 1, 0);
                Append(box, btnRow);

                var dmBtn = ButtonFor("Message");
                dmBtn.Tag = "primary";
                dmBtn.Dock = DockStyle.Top;
                dmBtn.Margin = Dpi.Pad(0, 8, 0, 0);
                dmBtn.Click += async (s, e) => {
                    d.Close();
                    await OpenDirectMessage(person.member_id);
                };
                Append(box, dmBtn);
            }

            d.Controls.Add(box);
            PaintControls(d, palette.Raised);
            d.KeyDown += (s, e) => {
                if (e.KeyCode != Keys.Escape) return;
                e.Handled = e.SuppressKeyPress = true;
                d.Close();
            };
            d.Deactivate += (s, e) => { if (d.Visible) d.Close(); };
            d.Disposed += (s, e) => {
                if (memberProfilePopover == d) {
                    memberProfilePopover = null;
                    memberProfileClosed = Environment.TickCount;
                }
            };
            return d;
        }

        void ShowMemberProfile(Member person, Control anchor, Point? screenPoint = null)
        {
            if (person == null || IsDisposed || palette == null) return;
            if (memberProfilePopover != null) {
                bool same = memberProfileId == person.member_id;
                CloseMemberProfile();
                if (same) return;
            } else if (memberProfileId == person.member_id && unchecked((uint)(Environment.TickCount - memberProfileClosed)) < 250) {
                return;
            }
            var d = BuildMemberProfilePopover(person);
            memberProfilePopover = d;
            memberProfileId = person.member_id;
            var owner = (anchor == null || anchor.IsDisposed) ? this : (anchor.FindForm() ?? this);
            var handle = d.Handle;
            d.PerformLayout();
            PositionMemberPopover(d, anchor, screenPoint);
            if (Motion.Enabled) d.Opacity = 0;
            d.Show(owner);
            PositionMemberPopover(d, anchor, screenPoint);
            Motion.Reveal(d);
        }

        static void PositionMemberPopover(Form popup, Control anchor, Point? screenPoint)
        {
            Rectangle area = Screen.FromPoint(screenPoint ?? (anchor != null ? anchor.PointToScreen(Point.Empty) : Cursor.Position)).WorkingArea;
            int gap = Dpi.S(8);
            int x, y;
            if (screenPoint.HasValue) {
                x = screenPoint.Value.X + gap;
                y = screenPoint.Value.Y - Dpi.S(16);
                if (x + popup.Width > area.Right - gap) x = screenPoint.Value.X - popup.Width - gap;
            } else if (anchor != null && !anchor.IsDisposed) {
                var pt = anchor.PointToScreen(Point.Empty);
                x = pt.X - popup.Width - gap;
                if (x < area.Left + gap) x = pt.X + anchor.Width + gap;
                y = pt.Y;
            } else {
                x = area.Left + (area.Width - popup.Width) / 2;
                y = area.Top + (area.Height - popup.Height) / 2;
            }
            x = Math.Max(area.Left + gap, Math.Min(area.Right - popup.Width - gap, x));
            y = Math.Max(area.Top + gap, Math.Min(area.Bottom - popup.Height - gap, y));
            popup.Location = new Point(x, y);
        }

        void ShowJoinedRoom()
        {
            if (!voiceConnected || mediaRoom == null) return;
            viewingVoice = true; conversation.Hide(); voiceView.Show(); voiceView.BringToFront();
            SelectViewedNode(mediaRoom);
            UpdateBreadcrumbs();
            UpdateReturnToVoiceButton();
            UpdateRoomStage();
        }
        void ShowConversation()
        {
            viewingVoice = false; voiceView.Hide(); conversation.Show(); conversation.BringToFront();
            channels.Invalidate();
            UpdateBreadcrumbs();
            UpdateReturnToVoiceButton();
        }
        void SelectViewedNode(Channel channel)
        {
            if (channel == null) return;
            var node = channels.Nodes.Find("channel-" + channel.channel_id, true).FirstOrDefault();
            bool wasBinding = binding; binding = true;
            try { if (node != null) channels.SelectedNode = node; }
            finally { binding = wasBinding; }
            channels.Invalidate();
        }
    }
}
