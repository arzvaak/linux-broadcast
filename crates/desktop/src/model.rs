use broadcast_protocol::{Device, Settings, Status, Tuning, defaults};

pub fn effect_info(id: &str) -> (&str, &str) {
    match id {
        "noise" => ("Noise Removal", "Reduce fans, clicks and background noise"),
        "bnr2" => ("BNR 2.0", "Experimental cleanup for recorded speech"),
        "room_echo" => ("Room Echo Removal", "Reduce reflections in untreated rooms"),
        "noise_room_echo" => (
            "Noise + Room Echo",
            "Reduce background noise and room reflections",
        ),
        "studio_voice" => (
            "Studio Voice",
            "Automatically improve thin or distant voices",
        ),
        _ => (id, ""),
    }
}

pub fn supports_gate(effect: &str) -> bool {
    matches!(effect, "noise" | "bnr2" | "noise_room_echo")
}

pub fn tune(settings: &mut Settings, tuning: Tuning) {
    settings.intensity = tuning.intensity;
    settings.vad = supports_gate(&settings.effect) && tuning.vad;
    settings.frame_ms = tuning.frame_ms;
}

pub fn select_effect(status: &mut Status, id: &str) {
    let tuning = status
        .tunings
        .get(id)
        .cloned()
        .unwrap_or_else(|| defaults(id));
    status.settings.effect = id.to_owned();
    tune(&mut status.settings, tuning);
}

fn resolve_device(devices: &[Device], selected: &mut String) {
    if selected.is_empty()
        && let Some(device) = devices
            .iter()
            .find(|d| d.is_default)
            .or_else(|| devices.first())
    {
        selected.clone_from(&device.name);
    }
}

pub fn resolve(status: &mut Status) {
    resolve_device(&status.inputs, &mut status.settings.input);
    resolve_device(&status.outputs, &mut status.settings.output);
    if !status.enabled
        && !status.effects.contains(&status.settings.effect)
        && let Some(first) = status.effects.first().cloned()
    {
        select_effect(status, &first);
    }
}

pub fn connected(devices: &[Device], id: &str) -> bool {
    devices.iter().any(|d| d.name == id)
}

pub fn device_options(devices: &[Device], id: &str) -> (Vec<String>, u32) {
    let mut labels = devices
        .iter()
        .map(|d| d.description.clone())
        .collect::<Vec<_>>();
    let index = devices
        .iter()
        .position(|d| d.name == id)
        .unwrap_or_else(|| {
            labels.push(if id.is_empty() {
                "No device connected".into()
            } else {
                format!("{id} · disconnected")
            });
            labels.len() - 1
        });
    (labels, index as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_input_is_never_substituted() {
        let mut status = Status::default();
        status.inputs.push(Device {
            name: "built-in".into(),
            ..Default::default()
        });
        status.inputs.push(Device {
            name: "usb".into(),
            is_default: true,
            ..Default::default()
        });
        resolve(&mut status);
        assert_eq!(status.settings.input, "usb");
        status.inputs.pop();
        resolve(&mut status);
        assert_eq!(status.settings.input, "usb");
        let (labels, index) = device_options(&status.inputs, &status.settings.input);
        assert_eq!(labels[index as usize], "usb · disconnected");
    }

    #[test]
    fn unavailable_effect_falls_back_to_saved_tuning() {
        let mut status = Status::default();
        status.effects.push("noise".into());
        status.tunings.insert(
            "noise".into(),
            Tuning {
                intensity: 0.45,
                vad: true,
                frame_ms: 10,
            },
        );
        resolve(&mut status);
        assert_eq!(status.settings.effect, "noise");
        assert_eq!(status.settings.intensity, 0.45);
        assert!(status.settings.vad);
        select_effect(&mut status, "studio_voice");
        assert!(!status.settings.vad);
        assert_eq!(status.settings.frame_ms, 10);
    }
}
