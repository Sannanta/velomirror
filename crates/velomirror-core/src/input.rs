use serde::{Deserialize, Serialize};

/// Pointer touch lifecycle action for remote device control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TouchAction {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Primary,
    Secondary,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyAction {
    Down,
    Up,
}

/// Normalized input events sent from Windows host to the mirrored device (Android scrcpy control).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputEvent {
    Touch {
        action: TouchAction,
        pointer_id: u64,
        /// Normalized X in `[0.0, 1.0]` mapped to the device's native width.
        x_norm: f32,
        /// Normalized Y in `[0.0, 1.0]` mapped to the device's native height.
        y_norm: f32,
        button: MouseButton,
    },
    Scroll {
        x_norm: f32,
        y_norm: f32,
        delta_x: f32,
        delta_y: f32,
    },
    AndroidKey {
        action: KeyAction,
        keycode: u32,
    },
    BackOrScreenOn,
    Home,
    AppSwitch,
}
