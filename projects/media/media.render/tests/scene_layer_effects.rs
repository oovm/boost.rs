//! 图层自带效果栈：只改这一层的平面，画布与其它层不受影响。
//!
//! 断言都写在渲染出的像素上，覆盖三条合同：效果在合成前作用于本层平面、
//! 参数越界在写任何一帧之前就被拒绝、以及没有效果的场景保持原样。

use media_render::scene_composite::{SceneSpec, render_scene_frame, render_scene_pixels};

/// 每个测试用自己的临时文件，互不干扰。
fn scratch(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join("media-scene-effects");
    std::fs::create_dir_all(&root).expect("scratch");
    root.join(name)
}

/// 一张铺满画布的黑白渐变填充层，附带一份效果栈声明。
fn gradient_layer(effects: &str) -> String {
    format!(
        r##"{{
            "fill": {{ "kind": "linear-gradient", "from": "#000000", "to": "#ffffff", "angle": 0 }},
            "effects": {effects}
        }}"##
    )
}

fn scene(layers: &[String]) -> SceneSpec {
    let body = layers.join(",");
    let text = format!(r##"{{ "width": 8, "height": 8, "fps": 24, "duration": 1, "layers": [{body}] }}"##);
    let value = data_text_json::data::parse_data(&text).expect("scene json");
    <SceneSpec as data_model::FromData>::from_data(&value).expect("scene json")
}

/// 逐像素红色通道去重后的数量，色阶量化的直接读数。
fn distinct_levels(rgba: &[u8]) -> usize {
    let mut levels: Vec<u8> = rgba.chunks_exact(4).map(|texel| texel[0]).collect();
    levels.sort_unstable();
    levels.dedup();
    levels.len()
}

/// 没有效果的场景保持渐变，加了色阶量化就只剩两个台阶。
#[test]
fn a_layer_effect_quantises_only_the_layer_it_belongs_to() {
    let plain = scene(&[gradient_layer("[]")]);
    let (bitmap, layers) = render_scene_pixels(&plain, 0.0).expect("plain");
    assert_eq!((bitmap.width, bitmap.height), (8, 8));
    assert_eq!(layers, 1);
    assert!(distinct_levels(&bitmap.rgba) >= 4, "the gradient keeps its steps, got {}", distinct_levels(&bitmap.rgba));

    let quantised = scene(&[gradient_layer(r##"[{ "kind": "posterize", "levels": 2 }]"##)]);
    let (bitmap, _) = render_scene_pixels(&quantised, 0.0).expect("posterized");
    assert!(distinct_levels(&bitmap.rgba) <= 3, "two levels survive the quantiser, got {}", distinct_levels(&bitmap.rgba));
}

/// 上层带效果时只改上层，下层的渐变照旧。
#[test]
fn an_effect_on_one_layer_leaves_the_layer_below_it_alone() {
    let bottom = gradient_layer("[]");
    let top = r##"{
        "fill": { "kind": "solid", "color": "#4080ff" },
        "transform": { "scale": 0.25 },
        "effects": [{ "kind": "duotone", "shadow": "#000000", "highlight": "#ff0000", "mix": 1 }]
    }"##
    .to_owned();
    let (bitmap, layers) = render_scene_pixels(&scene(&[bottom, top]), 0.0).expect("stacked");
    assert_eq!(layers, 2);
    let texel = |x: usize, y: usize| {
        let offset = ((y * 8) + x) * 4;
        [bitmap.rgba[offset], bitmap.rgba[offset + 1], bitmap.rgba[offset + 2]]
    };
    // 画布中央被上层覆盖：双色调按亮度铺成红黑之间，不再是原来的蓝。
    let centre = texel(4, 4);
    assert!(centre[0] > centre[2], "the duotone layer is no longer blue, got {centre:?}");
    assert_ne!(centre, [0x40, 0x80, 0xff], "the original fill survived the effect");
    // 左上角仍是下层渐变：灰（三通道相等）且暗，说明上层效果没有越界。
    let corner = texel(0, 0);
    assert!(corner[0] == corner[1] && corner[1] == corner[2] && corner[0] < 64, "the bottom layer stays a grey gradient, got {corner:?}");
}

/// 越界参数在写文件之前就被拒绝。
#[test]
fn an_out_of_range_layer_effect_is_refused_before_writing() {
    let spec = scene(&[gradient_layer(r##"[{ "kind": "posterize", "levels": 200 }]"##)]);
    let out = scratch("rejected.png");
    let _ = std::fs::remove_file(&out);
    let error = render_scene_frame(&spec, 0.0, &out).expect_err("levels 200 is out of range");
    assert_eq!(error.code(), "invalid_input");
    assert!(error.to_string().contains("scene layer 0 effect"), "{error}");
    assert!(!out.exists(), "nothing is written when the declaration is bad");
}

/// 效果参数可以是关键帧轨道，逐帧采样。
#[test]
fn a_keyframed_layer_effect_changes_between_frames() {
    let spec =
        scene(&[gradient_layer(r##"[{ "kind": "posterize", "levels": { "keys": [{ "at": 0, "value": 2 }, { "at": 1, "value": 16 }] } }]"##)]);
    let (early, _) = render_scene_pixels(&spec, 0.0).expect("frame 0");
    let (late, _) = render_scene_pixels(&spec, 1.0).expect("frame 24");
    assert!(distinct_levels(&early.rgba) <= 3, "the first frame is quantised to two levels");
    assert!(distinct_levels(&late.rgba) > distinct_levels(&early.rgba), "the track opens the quantiser up");
}
