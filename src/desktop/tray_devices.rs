//! W180: the page owns routing. Keep its opaque handles within one live call
//! and treat its next report, never a menu click, as the selected device.
use super::{Pages, TRAY_ITEMS, text::sanitize_line};
use serde_json::{Value, json};
use tray_icon::menu::{CheckMenuItem, MenuId, MenuItem, PredefinedMenuItem, Submenu};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Device {
    id: String,
    label: String,
    current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Devices {
    inputs: Vec<Device>,
    outputs: Vec<Device>,
}

impl Devices {
    pub(super) fn parse(state: &Value) -> Option<Self> {
        if !state["inputs"].is_array() && !state["outputs"].is_array() {
            return None; // Older page, including no listener for Settings.
        }
        let group = |list: &str, selected: &str| {
            let mut rows = Vec::new();
            for entry in state[list].as_array().into_iter().flatten().take(16) {
                let (Some(id), Some(raw)) = (entry["id"].as_str(), entry["label"].as_str()) else {
                    continue;
                };
                if id.is_empty()
                    || id.len() > 128
                    || id.chars().any(char::is_control)
                    || rows.iter().any(|d: &Device| d.id == id)
                {
                    continue;
                }
                let label = sanitize_line(raw, 64).replace('&', "&&");
                if !label.is_empty() {
                    rows.push(Device {
                        id: id.to_owned(),
                        label,
                        current: state[selected] == id,
                    });
                }
            }
            rows
        };
        Some(Self {
            inputs: group("inputs", "inputId"),
            outputs: group("outputs", "outputId"),
        })
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    page: u64,
    document: u64,
    call: u64,
    devices: Devices,
}

fn snapshot(pages: &Pages) -> Option<Snapshot> {
    let page = pages.servers.voice()?;
    Some(Snapshot {
        page,
        document: pages.views.get(&page)?.doc_gen,
        call: pages.servers.call_epoch(page)?,
        devices: pages.servers.voice_detail().devices?,
    })
}

pub(super) struct DeviceMenu {
    snapshot: Snapshot,
    menu: Submenu,
    choices: Vec<(CheckMenuItem, bool, Value)>,
    settings: MenuItem,
}

impl DeviceMenu {
    fn build(snapshot: Snapshot) -> Option<Self> {
        let menu = Submenu::new("Audio devices", true);
        let mut choices = Vec::new();
        for (title, action, group) in [
            ("Microphone", "select-input", &snapshot.devices.inputs),
            ("Output", "select-output", &snapshot.devices.outputs),
        ] {
            if group.is_empty() {
                continue;
            }
            menu.append(&MenuItem::new(title, false, None)).ok()?;
            for d in group {
                let item = CheckMenuItem::new(&d.label, true, d.current, None);
                menu.append(&item).ok()?;
                choices.push((item, d.current, json!({"action":action,"id":d.id})));
            }
            menu.append(&PredefinedMenuItem::separator()).ok()?;
        }
        let settings = MenuItem::new("Voice && audio…", true, None);
        menu.append(&settings).ok()?;
        Some(Self {
            snapshot,
            menu,
            choices,
            settings,
        })
    }

    fn resolve(&self, current: &Snapshot, id: &MenuId) -> Option<Value> {
        if current != &self.snapshot {
            return None;
        }
        if id == self.settings.id() {
            return Some(json!({"action":"open-audio-settings"}));
        }
        let (item, checked, detail) = self.choices.iter().find(|(item, ..)| item.id() == id)?;
        item.set_checked(*checked);
        Some(detail.clone())
    }
}

pub(super) fn refresh(pages: &Pages) {
    let current = snapshot(pages);
    TRAY_ITEMS.with(|items| {
        let mut items = items.borrow_mut();
        let Some(handles) = items.as_mut() else {
            return;
        };
        if handles.devices.as_ref().map(|m| &m.snapshot) == current.as_ref() {
            return;
        }
        if let Some(old) = handles.devices.take() {
            let _ = handles.menu.remove(&old.menu);
        }
        if let Some(next) = current.and_then(DeviceMenu::build)
            && handles.menu.insert(&next.menu, 4).is_ok()
        {
            handles.devices = Some(next);
        }
    })
}

pub(super) fn action(pages: &Pages, id: &MenuId) -> Option<(u64, Value)> {
    let current = snapshot(pages)?;
    TRAY_ITEMS.with(|items| {
        let items = items.borrow();
        let menu = items.as_ref()?.devices.as_ref()?;
        Some((current.page, menu.resolve(&current, id)?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_pages_omit_the_menu_and_device_labels_are_bounded_plain_text() {
        assert!(Devices::parse(&json!({"connected":true})).is_none());
        let outputs = (0..20)
            .map(|id| json!({"id":id.to_string(),"label":"x".repeat(90)}))
            .collect::<Vec<_>>();
        let devices = Devices::parse(&json!({
            "inputs":[{"id":"a","label":"A&B\n\u{202e}Mic"}, {"id":"a","label":"Duplicate"},
                {"id":"b","label":" "}, {"id":"","label":"Unknown"}, {"id":"x".repeat(129),"label":"Bad"}],
            "outputs":outputs, "inputId":"a","outputId":"9"
        })).unwrap();
        assert_eq!(devices.inputs.len(), 1);
        assert_eq!(devices.inputs[0].label, "A&&B Mic");
        assert!(devices.inputs[0].current);
        assert_eq!(devices.outputs.len(), 16);
        assert_eq!(devices.outputs[0].label.len(), 64);
        assert!(devices.outputs[9].current);
    }

    #[test]
    fn clicks_require_the_same_document_call_and_list_and_wait_for_confirmation() {
        // Construct menu handles without attaching them to a window or tray.
        let make = || Snapshot {
            page: 4,
            document: 5,
            call: 6,
            devices: Devices::parse(&json!({
                "inputs":[{"id":"i0","label":"Mic"},{"id":"i1","label":"Mic"}],"inputId":"i0",
                "outputs":[{"id":"o0","label":"Speakers"}]
            }))
            .unwrap(),
        };
        let menu = DeviceMenu::build(make()).unwrap();
        let mut now = make();
        let choice = &menu.choices[1].0;
        choice.set_checked(true);
        assert_eq!(
            menu.resolve(&now, choice.id()).unwrap(),
            json!({"action":"select-input","id":"i1"})
        );
        assert!(menu.choices[0].0.is_checked() && !choice.is_checked());
        assert_eq!(
            menu.resolve(&now, menu.choices[2].0.id()).unwrap(),
            json!({"action":"select-output","id":"o0"})
        );
        assert_eq!(
            menu.resolve(&now, menu.settings.id()).unwrap(),
            json!({"action":"open-audio-settings"})
        );
        assert!(
            menu.resolve(&now, DeviceMenu::build(make()).unwrap().settings.id())
                .is_none()
        );
        for stale in [
            Snapshot { page: 7, ..make() },
            Snapshot {
                document: 9,
                ..make()
            },
            Snapshot { call: 8, ..make() },
        ] {
            assert!(menu.resolve(&stale, choice.id()).is_none());
        }
        now.devices.inputs.pop();
        assert!(menu.resolve(&now, choice.id()).is_none());
    }
}
