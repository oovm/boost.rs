use sparkle_input::{
    ActionMap, AimMode, ButtonState, GamepadAxis, GamepadButton, Input, Key, MouseBtn, MoveBindings, apply_deadzone, normalize_stick, read_aim,
    read_move,
};

#[test]
fn key_edges_survive_only_until_next_begin_frame() {
    let mut input = Input::default();
    input.on_key(Key::W, ButtonState::Pressed);
    input.on_key(Key::W, ButtonState::Pressed);
    assert!(input.key_down(Key::W));
    assert!(input.key_pressed(Key::W));
    assert_eq!(input.keys_pressed().filter(|key| *key == Key::W).count(), 1);

    input.begin_frame();
    assert!(input.key_down(Key::W));
    assert!(!input.key_pressed(Key::W));

    input.on_key(Key::W, ButtonState::Released);
    assert!(!input.key_down(Key::W));
    assert!(input.key_released(Key::W));

    input.begin_frame();
    input.on_key(Key::W, ButtonState::Released);
    assert!(!input.key_released(Key::W));
}

#[test]
fn mouse_transients_reset_but_position_and_buttons_hold() {
    let mut input = Input::default();
    input.on_cursor(120.0, -30.0);
    input.on_mouse_delta(4.0, 5.0);
    input.on_mouse_delta(-1.0, 2.0);
    input.on_wheel(0.5);
    input.on_text("ab");
    input.on_text("c");
    input.on_mouse_button(MouseBtn::Left, ButtonState::Pressed);
    input.on_mouse_button(MouseBtn::Left, ButtonState::Pressed);

    assert_eq!(input.mouse_pos(), (120.0, -30.0));
    assert_eq!(input.mouse_delta(), (3.0, 7.0));
    assert_eq!(input.wheel(), 0.5);
    assert_eq!(input.text(), "abc");
    assert!(input.mouse_down(MouseBtn::Left));
    assert!(input.mouse_pressed(MouseBtn::Left));

    input.begin_frame();
    input.on_mouse_button(MouseBtn::Left, ButtonState::Released);
    assert_eq!(input.mouse_delta(), (0.0, 0.0));
    assert_eq!(input.wheel(), 0.0);
    assert_eq!(input.text(), "");
    assert_eq!(input.mouse_pos(), (120.0, -30.0));
    assert!(!input.mouse_down(MouseBtn::Left));
    assert!(input.mouse_released(MouseBtn::Left));
}

#[test]
fn ime_preedit_persists_until_commit_and_commit_clears_it() {
    let mut input = Input::default();
    input.on_ime_preedit("ni", Some((1, 2)));
    input.begin_frame();
    assert_eq!(input.composition(), "ni");
    assert_eq!(input.composition_cursor(), Some((1, 2)));

    input.on_ime_commit("你");
    assert_eq!(input.composition(), "");
    assert_eq!(input.composition_cursor(), None);
    assert_eq!(input.text(), "你");

    input.begin_frame();
    input.on_ime_preedit("hao", None);
    input.on_ime_preedit("", None);
    assert_eq!(input.composition(), "");
    assert_eq!(input.composition_cursor(), None);
}

#[test]
fn gamepad_edges_and_axes_reset_and_clamp() {
    let mut input = Input::default();
    {
        let pad = input.gamepad_mut();
        pad.connected = true;
        pad.set_axis(GamepadAxis::LeftX, 2.0);
        pad.set_axis(GamepadAxis::LeftY, f32::NAN);
        pad.on_button(GamepadButton::South, ButtonState::Pressed);
        pad.on_button(GamepadButton::South, ButtonState::Pressed);
    }
    assert_eq!(input.gamepad().left_stick(), (1.0, 0.0));
    assert!(input.gamepad().button_down(GamepadButton::South));
    assert!(input.gamepad().button_pressed(GamepadButton::South));

    input.begin_frame();
    assert!(input.gamepad().connected);
    assert!(input.gamepad().button_down(GamepadButton::South));
    assert!(!input.gamepad().button_pressed(GamepadButton::South));
    input.gamepad_mut().on_button(GamepadButton::South, ButtonState::Released);
    assert!(input.gamepad().button_released(GamepadButton::South));
}

#[test]
fn action_map_and_twin_stick_read_keyboard_and_gamepad() {
    let mut map = ActionMap::new();
    map.bind_key("move_left", Key::A)
        .bind_key("move_right", Key::D)
        .bind_key("move_up", Key::W)
        .bind_key("move_down", Key::S)
        .bind_mouse("fire", MouseBtn::Left)
        .bind_gamepad("fire", GamepadButton::South);

    let mut input = Input::default();
    input.on_key(Key::A, ButtonState::Pressed);
    input.on_key(Key::D, ButtonState::Pressed);
    input.on_mouse_button(MouseBtn::Left, ButtonState::Pressed);
    assert_eq!(map.axis(&input, "move_left", "move_right"), 0.0);
    assert!(map.pressed(&input, "fire"));
    assert_eq!(read_move(&input, &map, &MoveBindings::default(), 0.2), (0.0, 0.0));

    input.on_key(Key::D, ButtonState::Released);
    input.begin_frame();
    input.on_key(Key::W, ButtonState::Pressed);
    let (x, y) = read_move(&input, &map, &MoveBindings::default(), 0.2);
    assert!((x + std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-5);
    assert!((y + std::f32::consts::FRAC_1_SQRT_2).abs() < 1.0e-5);

    let mut pad = Input::default();
    pad.gamepad_mut().connected = true;
    pad.gamepad_mut().set_axis(GamepadAxis::LeftX, 0.8);
    pad.gamepad_mut().set_axis(GamepadAxis::LeftY, 0.6);
    let (gx, gy) = read_move(&pad, &map, &MoveBindings::default(), 0.2);
    assert!((gx - 0.75).abs() < 1.0e-5);
    assert!((gy - 0.5).abs() < 1.0e-5);
}

#[test]
fn deadzone_pointer_and_mouse_delta_aim_are_deterministic() {
    assert_eq!(apply_deadzone(0.1, 0.2), 0.0);
    assert!((apply_deadzone(0.6, 0.2) - 0.5).abs() < 1.0e-5);
    assert_eq!(normalize_stick(0.0, 0.0, 0.2), (0.0, 0.0));

    let mut input = Input::default();
    input.on_cursor(13.0, 4.0);
    let (x, y) = read_aim(&input, AimMode::Pointer { anchor_x: 10.0, anchor_y: 4.0 }, 0.2);
    assert!((x - 1.0).abs() < 1.0e-5);
    assert!(y.abs() < 1.0e-5);

    input.begin_frame();
    input.on_mouse_delta(3.0, 4.0);
    let (x, y) = read_aim(&input, AimMode::MouseDelta { sensitivity: 1.0 }, 0.2);
    assert!((x - 0.6).abs() < 1.0e-5);
    assert!((y - 0.8).abs() < 1.0e-5);
}
