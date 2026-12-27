//! The v6 common-controls manifest supplies native accessibility, focus and
//! per-monitor DPI handling. Keep the owner so the dialog follows its monitor.
use windows::{
    Win32::{
        Foundation::HWND,
        UI::{
            Controls::{
                TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDF_ALLOW_DIALOG_CANCELLATION,
                TDF_POSITION_RELATIVE_TO_WINDOW, TaskDialogIndirect,
            },
            WindowsAndMessaging::IDCANCEL,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const ACT: i32 = 100;

pub fn confirm(owner: Option<HWND>, question: &str, body: &str, verb: &str) -> bool {
    show(owner, question, body, Some(verb), native)
}

pub fn dismiss(body: &str) {
    show(None, "Noise couldn’t start", body, None, native);
}

fn native(config: &TASKDIALOGCONFIG) -> Option<i32> {
    let mut button = 0;
    super::watchdog::modal_loop(true);
    // SAFETY: show owns every string and button until the modal call returns.
    let result = unsafe { TaskDialogIndirect(config, Some(&mut button), None, None) };
    super::watchdog::modal_loop(false);
    result.ok().map(|_| button)
}

fn show(
    owner: Option<HWND>,
    question: &str,
    body: &str,
    verb: Option<&str>,
    display: impl FnOnce(&TASKDIALOGCONFIG) -> Option<i32>,
) -> bool {
    // Don't truncate a server name or fingerprint at an embedded NUL.
    if question.contains('\0') || body.contains('\0') {
        return false;
    }
    let title = HSTRING::from(question);
    let text = HSTRING::from(body);
    let action = HSTRING::from(verb.unwrap_or_default());
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: IDCANCEL.0,
            pszButtonText: if verb.is_some() {
                w!("Cancel")
            } else {
                w!("Dismiss")
            },
        },
        TASKDIALOG_BUTTON {
            nButtonID: ACT,
            pszButtonText: PCWSTR(action.as_ptr()),
        },
    ];
    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION;
    if owner.is_some() {
        flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
    }
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner.unwrap_or_default(),
        dwFlags: flags,
        pszWindowTitle: w!("Noise"),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: if verb.is_some() { 2 } else { 1 },
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    display(&config) == Some(ACT) && verb.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_prompts_put_cancel_first_and_require_the_named_action() {
        for verb in [
            "Remove",
            "Replace",
            "Link",
            "Propose",
            "Accept",
            "Update and restart",
        ] {
            for result in [None, Some(IDCANCEL.0), Some(ACT)] {
                let accepted = show(
                    Some(HWND::default()),
                    "Question?",
                    "Body",
                    Some(verb),
                    |cfg| {
                        let (count, default, flags) =
                            (cfg.cButtons, cfg.nDefaultButton, cfg.dwFlags);
                        assert_eq!(count, 2);
                        assert_eq!(default, IDCANCEL.0);
                        assert!(flags.contains(TDF_POSITION_RELATIVE_TO_WINDOW));
                        assert!(flags.contains(TDF_ALLOW_DIALOG_CANCELLATION));
                        // SAFETY: show retains both buttons and terminated labels while displaying.
                        unsafe {
                            let cancel = *cfg.pButtons;
                            let action = *cfg.pButtons.add(1);
                            let ids = (cancel.nButtonID, action.nButtonID);
                            assert_eq!(ids, (IDCANCEL.0, ACT));
                            let (first, last) = (cancel.pszButtonText, action.pszButtonText);
                            assert_eq!(first.to_string().unwrap(), "Cancel");
                            assert_eq!(last.to_string().unwrap(), verb);
                        }
                        result
                    },
                );
                assert_eq!(accepted, result == Some(ACT));
            }
        }
        assert!(!show(
            None,
            "Remove?",
            "site\0suffix",
            Some("Remove"),
            |_| panic!()
        ));
        assert!(!show(None, "Warning", "Body", None, |cfg| {
            let count = cfg.cButtons;
            assert_eq!(count, 1);
            Some(ACT)
        }));
    }
}
