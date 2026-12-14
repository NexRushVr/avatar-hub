use std::mem::{align_of, offset_of, size_of};

use super::*;

const HEADER: &str = include_str!("../../../../../third_party/openvr/openvr.h");

fn methods(class: &str) -> Vec<&'static str> {
    HEADER
        .split_once(&format!("class {class}\n"))
        .or_else(|| HEADER.split_once(&format!("class {class}\r\n")))
        .unwrap()
        .1
        .split_once("};")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("virtual "))
        .map(|line| {
            line.split_once('(')
                .unwrap()
                .0
                .split_whitespace()
                .last()
                .unwrap()
                .trim_start_matches('*')
        })
        .collect()
}

#[test]
fn openvr_table_slots_follow_vendored_header() {
    assert_eq!(size_of::<*const c_void>(), 8);
    let pointer = size_of::<*const c_void>();
    let overlay = methods("IVROverlay");
    for (offset, method) in [
        (offset_of!(OverlayTable, destroy), "DestroyOverlay"),
        (offset_of!(OverlayTable, set_flag), "SetOverlayFlag"),
        (
            offset_of!(OverlayTable, set_width),
            "SetOverlayWidthInMeters",
        ),
        (offset_of!(OverlayTable, is_visible), "IsOverlayVisible"),
        (offset_of!(OverlayTable, poll_event), "PollNextOverlayEvent"),
        (offset_of!(OverlayTable, set_input), "SetOverlayInputMethod"),
        (
            offset_of!(OverlayTable, set_mouse_scale),
            "SetOverlayMouseScale",
        ),
        (offset_of!(OverlayTable, set_texture), "SetOverlayTexture"),
        (
            offset_of!(OverlayTable, clear_texture),
            "ClearOverlayTexture",
        ),
        (offset_of!(OverlayTable, set_raw), "SetOverlayRaw"),
        (
            offset_of!(OverlayTable, create_dashboard),
            "CreateDashboardOverlay",
        ),
    ] {
        assert_eq!(offset % pointer, 0);
        assert_eq!(overlay[offset / pointer], method);
    }
    let system = methods("IVRSystem");
    assert_eq!(
        system[offset_of!(SystemTable, poll_event) / pointer],
        "PollNextEvent"
    );
    assert_eq!(
        system[offset_of!(SystemTable, acknowledge_quit) / pointer],
        "AcknowledgeQuit_Exiting"
    );
    let notifications = methods("IVRNotifications");
    assert_eq!(offset_of!(NotificationTable, create) / pointer, 0);
    assert_eq!(notifications[0], "CreateNotification");
    for version in [OVERLAY_VERSION, SYSTEM_VERSION, NOTIFICATION_VERSION] {
        let name = version.to_str().unwrap().strip_prefix("FnTable:").unwrap();
        let interface = name.split_once('_').unwrap().0;
        assert!(HEADER.contains(&format!("{interface}_Version = \"{name}\"")));
    }
}

#[test]
fn keyboard_slots_match_header() {
    let pointer = size_of::<*const c_void>();
    let overlay = methods("IVROverlay");
    for (offset, method) in [
        (
            offset_of!(OverlayTable, show_keyboard_for_overlay),
            "ShowKeyboardForOverlay",
        ),
        (
            offset_of!(OverlayTable, get_keyboard_text),
            "GetKeyboardText",
        ),
        (offset_of!(OverlayTable, hide_keyboard), "HideKeyboard"),
    ] {
        assert_eq!(offset % pointer, 0);
        assert_eq!(overlay[offset / pointer], method);
    }
    for (name, value) in [
        ("VREvent_KeyboardDone", KEYBOARD_DONE),
        ("VREvent_KeyboardClosed", KEYBOARD_CLOSED),
        ("k_EGamepadTextInputModeNormal", KEYBOARD_NORMAL as u32),
        (
            "k_EGamepadTextInputLineModeSingleLine",
            KEYBOARD_SINGLE_LINE as u32,
        ),
        (
            "k_EGamepadTextInputLineModeMultipleLines",
            KEYBOARD_MULTIPLE_LINES as u32,
        ),
    ] {
        assert_eq!(enum_value(name), value, "{name}");
    }
}

#[test]
fn keyboard_text_is_utf8_trimmed() {
    assert_eq!(keyboard_text("Rosé 🌸\0ignored".as_bytes()), "Rosé 🌸");
    assert_eq!(keyboard_text(b"Ros\xc3\xa9 \xf0\x9f\0"), "Rosé ");
}

fn enum_value(name: &str) -> u32 {
    let expr = HEADER
        .lines()
        .filter_map(|line| line.trim().split_once('='))
        .find(|(left, _)| left.trim() == name)
        .unwrap()
        .1
        .split(',')
        .next()
        .unwrap()
        .trim();
    if let Some((left, right)) = expr.split_once("<<") {
        left.trim().parse::<u32>().unwrap() << right.trim().parse::<u32>().unwrap()
    } else if let Some(hex) = expr.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).unwrap()
    } else {
        expr.parse().unwrap()
    }
}

#[test]
fn texture_t_layout_matches_header() {
    let fields: Vec<_> = HEADER
        .split_once("struct Texture_t")
        .unwrap()
        .1
        .split_once('{')
        .unwrap()
        .1
        .split_once("};")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| line.trim().split_once(';').map(|(field, _)| field))
        .collect();
    assert_eq!(
        fields,
        [
            "void* handle",
            "ETextureType eType",
            "EColorSpace eColorSpace"
        ]
    );
    assert_eq!((size_of::<Texture>(), align_of::<Texture>()), (16, 8));
    assert_eq!(offset_of!(Texture, handle), 0);
    assert_eq!(offset_of!(Texture, kind), 8);
    assert_eq!(offset_of!(Texture, color_space), 12);
    assert_eq!(
        enum_value("TextureType_DirectX"),
        TEXTURE_TYPE_DIRECTX as u32
    );
    assert_eq!(enum_value("ColorSpace_Auto"), COLOR_SPACE_AUTO as u32);
}

#[test]
fn event_constants_and_win64_layout() {
    for (name, value) in [
        ("VRApplication_Background", BACKGROUND as u32),
        ("VROverlayInputMethod_Mouse", INPUT_MOUSE as u32),
        (
            "VROverlayFlags_SendVRSmoothScrollEvents",
            SMOOTH_SCROLL as u32,
        ),
        ("VREvent_Quit", QUIT),
        ("VREvent_MouseMove", MOUSE_MOVE),
        ("VREvent_MouseButtonDown", MOUSE_DOWN),
        ("VREvent_MouseButtonUp", MOUSE_UP),
        ("VREvent_FocusLeave", FOCUS_LEAVE),
        ("VREvent_ScrollDiscrete", SCROLL_DISCRETE),
        ("VREvent_ScrollSmooth", SCROLL_SMOOTH),
        ("VREvent_OverlayHidden", OVERLAY_HIDDEN),
        ("VRMouseButton_Left", MOUSE_LEFT),
        ("VRMouseButton_Right", MOUSE_RIGHT),
        ("VRMouseButton_Middle", MOUSE_MIDDLE),
        ("EVRNotificationType_Transient", TRANSIENT as u32),
        ("EVRNotificationStyle_None", NOTIFICATION_STYLE_NONE as u32),
    ] {
        assert_eq!(enum_value(name), value, "{name}");
    }
    let reserved = HEADER
        .split_once("struct VREvent_Reserved_t")
        .unwrap()
        .1
        .split_once("};")
        .unwrap()
        .0;
    let reserved_len = reserved.matches("uint64_t reserved").count() * size_of::<u64>();
    assert_eq!(
        (size_of::<EventData>(), align_of::<EventData>()),
        (reserved_len, 8)
    );
    assert_eq!((size_of::<Event>(), align_of::<Event>()), (64, 8));
    assert_eq!(offset_of!(Event, kind), 0);
    assert_eq!(offset_of!(Event, device), 4);
    assert_eq!(offset_of!(Event, age_seconds), 8);
    assert_eq!(offset_of!(Event, data), 16);
    assert_eq!(size_of::<Mouse>(), 16);
    assert_eq!(offset_of!(Mouse, button), 8);
    assert_eq!(offset_of!(Mouse, cursor_index), 12);
    assert_eq!(size_of::<Scroll>(), 20);
    assert_eq!(offset_of!(Scroll, viewport_scale), 12);
    assert_eq!(offset_of!(Scroll, cursor_index), 16);
    assert_eq!(
        (
            size_of::<NotificationBitmap>(),
            align_of::<NotificationBitmap>()
        ),
        (24, 8)
    );
    assert_eq!(offset_of!(NotificationBitmap, data), 0);
    assert_eq!(offset_of!(NotificationBitmap, width), 8);
    assert_eq!(offset_of!(NotificationBitmap, height), 12);
    assert_eq!(offset_of!(NotificationBitmap, bytes_per_pixel), 16);
}
