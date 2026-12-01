//! Read the active target signal for the output that contains the fixture.
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::mem::size_of;
use windows::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
};

#[derive(Serialize)]
pub(super) struct Target {
    name: String,
    output_technology: i32,
    path_refresh_hz: Option<f64>,
    signal_refresh_hz: Option<f64>,
    signal_size: Option<[u32; 2]>,
}

fn name(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

fn hz(ratio: DISPLAYCONFIG_RATIONAL) -> Option<f64> {
    (ratio.Denominator != 0).then(|| f64::from(ratio.Numerator) / f64::from(ratio.Denominator))
}

pub(super) fn targets(source: Option<&str>) -> Result<Vec<Target>> {
    let expected = source.context("generated window has no associated output")?;
    for _ in 0..3 {
        let (mut paths, mut modes) = (0, 0);
        // Both arrays are sized by the OS. The active topology may change
        // between these two calls; in that case query the new sizes.
        unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) }
            .ok()?;
        let mut path_data = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut mode_data = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        let result = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut paths,
                path_data.as_mut_ptr(),
                &mut modes,
                mode_data.as_mut_ptr(),
                None,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        result.ok()?;
        let mut targets = Vec::new();
        for path in &path_data[..paths as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != ERROR_SUCCESS.0 as i32
                || !name(&source.viewGdiDeviceName).eq_ignore_ascii_case(expected)
            {
                continue;
            }
            let target = path.targetInfo;
            let mut device = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: target.adapterId,
                    id: target.id,
                },
                ..Default::default()
            };
            // We requested legacy path indices (no virtual-mode union).
            let signal = mode_data[..modes as usize]
                .get(unsafe { target.Anonymous.modeInfoIdx } as usize)
                .filter(|m| {
                    m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_TARGET
                        && m.adapterId == target.adapterId
                        && m.id == target.id
                })
                .map(|m| unsafe { m.Anonymous.targetMode.targetVideoSignalInfo });
            let friendly = unsafe { DisplayConfigGetDeviceInfo(&mut device.header) };
            targets.push(Target {
                name: if friendly == 0 {
                    name(&device.monitorFriendlyDeviceName)
                } else {
                    String::new()
                },
                output_technology: target.outputTechnology.0,
                path_refresh_hz: hz(target.refreshRate),
                signal_refresh_hz: signal.and_then(|s| hz(s.vSyncFreq)),
                signal_size: signal.map(|s| [s.activeSize.cx, s.activeSize.cy]),
            });
        }
        ensure!(!targets.is_empty(), "no active target matched {expected}");
        return Ok(targets);
    }
    bail!("active display topology kept changing")
}
