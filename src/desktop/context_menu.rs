//! WebView2 context-menu filtering for Noise for Windows (W199).
//!
//! Keeps Windows' native text-editing and spell-check menu in editable fields
//! (composer, search, settings inputs, launcher server input) while stripping
//! browser-only commands (Back, Forward, Reload, Save as, Print, Inspect, Web
//! capture, Share, Read aloud, links/images) and suppressing WebView2's page
//! menu everywhere else.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuItemKind {
    Command,
    CheckBox,
    Radio,
    Separator,
    Submenu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItemDesc {
    pub kind: MenuItemKind,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuFilterPlan {
    /// Suppress WebView2's menu altogether (`args.SetHandled(true)`).
    Suppress,
    /// Keep every item as-is.
    KeepAll,
    /// Remove the listed item indices in strictly descending order so
    /// `RemoveValueAtIndex` stays valid for each removal.
    RemoveDescending(Vec<usize>),
}

/// WebView2 built-in item names explicitly allowed inside editable text fields.
const ALLOWED_EDIT_ITEMS: &[&str] = &[
    "undo",
    "redo",
    "cut",
    "copy",
    "paste",
    "pasteAndMatchStyle",
    "delete",
    "selectAll",
    "spellCheck",
    "writingDirection",
    "emoji",
];

/// WebView2 submenu names allowed inside editable text fields.
const ALLOWED_EDIT_SUBMENUS: &[&str] = &["spellCheck", "writingDirection", "emoji"];

/// WebView2 browser/page/link/image/devtools item names that must never appear,
/// even if a text field sits over a link or image or Edge adds page chrome.
const BLOCKED_ITEMS: &[&str] = &[
    "back",
    "forward",
    "reload",
    "saveAs",
    "print",
    "inspectElement",
    "inspect",
    "viewSource",
    "createQrCode",
    "webCapture",
    "share",
    "readAloud",
    "openLinkInNewWindow",
    "openLinkInNewTab",
    "copyLinkLocation",
    "saveLinkAs",
    "saveImageAs",
    "copyImage",
    "copyImageLocation",
    "openImageInNewTab",
    "search",
    "smartSelect",
    "webSelect",
    "translate",
    "extension",
    "moreTools",
    "sidebarSearch",
    "collections",
    "loop",
    "showAudioControls",
    "copyLinkToHighlight",
    "addComment",
    "miniMenu",
    "copilot",
];

fn keep_in_editable(item: &MenuItemDesc) -> bool {
    let name = item.name.as_str();
    if BLOCKED_ITEMS.contains(&name) {
        return false;
    }
    match item.kind {
        MenuItemKind::Separator => true,
        MenuItemKind::Submenu => ALLOWED_EDIT_SUBMENUS.contains(&name),
        // WebView2 surfaces spelling suggestion words, "Add to dictionary" and
        // "Ignore" as `Command` items named `"other"` (or spell-check names).
        MenuItemKind::Command => ALLOWED_EDIT_ITEMS.contains(&name) || name == "other",
        MenuItemKind::CheckBox | MenuItemKind::Radio => ALLOWED_EDIT_ITEMS.contains(&name),
    }
}

/// Decide how to filter a WebView2 `ContextMenuRequested` item list.
///
/// - Editable fields (`is_editable`): keep edit + spelling items, strip all
///   browser/page/devtools/link/image entries, and collapse stray separators.
/// - Non-editable selection in the built-in launcher (`is_launcher &&
///   has_selection`): allow only `copy` so fingerprints and errors can be
///   copied with a right-click.
/// - Everything else: suppress WebView2's menu completely.
pub fn filter_menu(
    is_editable: bool,
    is_launcher: bool,
    has_selection: bool,
    items: &[MenuItemDesc],
) -> MenuFilterPlan {
    if !is_editable {
        if is_launcher && has_selection {
            let keep: Vec<bool> = items
                .iter()
                .map(|item| item.kind == MenuItemKind::Command && item.name == "copy")
                .collect();
            return finalize_plan(items, keep);
        }
        return MenuFilterPlan::Suppress;
    }
    let keep: Vec<bool> = items.iter().map(keep_in_editable).collect();
    finalize_plan(items, keep)
}

fn finalize_plan(items: &[MenuItemDesc], mut keep: Vec<bool>) -> MenuFilterPlan {
    // Collapse leading and consecutive separators.
    let mut prev_was_sep = true;
    for (i, item) in items.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if item.kind == MenuItemKind::Separator {
            if prev_was_sep {
                keep[i] = false;
            } else {
                prev_was_sep = true;
            }
        } else {
            prev_was_sep = false;
        }
    }
    // Trim trailing separators.
    for i in (0..items.len()).rev() {
        if !keep[i] {
            continue;
        }
        if items[i].kind == MenuItemKind::Separator {
            keep[i] = false;
        } else {
            break;
        }
    }

    let kept_commands = items
        .iter()
        .enumerate()
        .any(|(i, item)| keep[i] && item.kind != MenuItemKind::Separator);
    if !kept_commands {
        return MenuFilterPlan::Suppress;
    }

    let remove: Vec<usize> = keep
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(i, &k)| (!k).then_some(i))
        .collect();
    if remove.is_empty() {
        MenuFilterPlan::KeepAll
    } else {
        MenuFilterPlan::RemoveDescending(remove)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str) -> MenuItemDesc {
        MenuItemDesc {
            kind: MenuItemKind::Command,
            name: name.to_owned(),
        }
    }

    fn sub(name: &str) -> MenuItemDesc {
        MenuItemDesc {
            kind: MenuItemKind::Submenu,
            name: name.to_owned(),
        }
    }

    fn sep() -> MenuItemDesc {
        MenuItemDesc {
            kind: MenuItemKind::Separator,
            name: String::new(),
        }
    }

    fn apply(items: &[MenuItemDesc], plan: MenuFilterPlan) -> Option<Vec<String>> {
        match plan {
            MenuFilterPlan::Suppress => None,
            MenuFilterPlan::KeepAll => Some(items.iter().map(|i| i.name.clone()).collect()),
            MenuFilterPlan::RemoveDescending(indices) => {
                // Verify strictly descending order for RemoveValueAtIndex.
                assert!(indices.windows(2).all(|w| w[0] > w[1]));
                let mut out: Vec<_> = items.to_vec();
                for idx in indices {
                    out.remove(idx);
                }
                Some(out.into_iter().map(|i| i.name).collect())
            }
        }
    }

    #[test]
    fn editable_field_keeps_edit_and_spelling_and_strips_browser_chrome() {
        let items = vec![
            cmd("other"), // spelling suggestion word
            cmd("other"), // Add to dictionary
            sep(),
            cmd("emoji"),
            sep(),
            cmd("undo"),
            cmd("redo"),
            sep(),
            cmd("cut"),
            cmd("copy"),
            cmd("paste"),
            cmd("pasteAndMatchStyle"),
            cmd("selectAll"),
            sep(),
            sub("spellCheck"),
            sub("writingDirection"),
            sep(),
            cmd("search"),
            cmd("webCapture"),
            cmd("share"),
            cmd("readAloud"),
            cmd("print"),
            cmd("saveAs"),
            cmd("inspectElement"),
            sub("other"), // e.g. More actions submenu
        ];
        let kept = apply(&items, filter_menu(true, false, true, &items)).unwrap();
        assert_eq!(
            kept,
            vec![
                "other",
                "other",
                "",
                "emoji",
                "",
                "undo",
                "redo",
                "",
                "cut",
                "copy",
                "paste",
                "pasteAndMatchStyle",
                "selectAll",
                "",
                "spellCheck",
                "writingDirection",
            ]
        );
    }

    #[test]
    fn non_editable_server_page_is_always_suppressed() {
        let items = vec![
            cmd("back"),
            cmd("reload"),
            cmd("copy"),
            cmd("inspectElement"),
        ];
        assert_eq!(
            filter_menu(false, false, false, &items),
            MenuFilterPlan::Suppress
        );
        assert_eq!(
            filter_menu(false, false, true, &items),
            MenuFilterPlan::Suppress
        );
    }

    #[test]
    fn non_editable_launcher_allows_only_copy_when_text_is_selected() {
        let items = vec![
            cmd("copy"),
            sep(),
            cmd("search"),
            cmd("print"),
            cmd("inspectElement"),
        ];
        assert_eq!(
            filter_menu(false, true, false, &items),
            MenuFilterPlan::Suppress
        );
        let kept = apply(&items, filter_menu(false, true, true, &items)).unwrap();
        assert_eq!(kept, vec!["copy"]);
    }

    #[test]
    fn editable_field_with_only_blocked_items_suppresses_cleanly() {
        let items = vec![sep(), cmd("reload"), sep(), cmd("inspectElement"), sep()];
        assert_eq!(
            filter_menu(true, false, false, &items),
            MenuFilterPlan::Suppress
        );
    }
}
