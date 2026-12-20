//! 图块场景：一份调色板下的图块库，按层摆进格子里导出成一张位图。
//!
//! 与 [`crate::render_sheet`] 的分工是共享面：精灵表的每一帧都是独立作品，
//! 各自带调色板；场景是一幅画，所有图块共用一份调色板，层与层之间、格与格
//! 之间都按同一套索引合成，换色只改一处。
//!
//! 合同：
//! - 每层格子数必须等于 `columns * rows`，多写或少写都是布局算错，不静默忽略；
//! - 格子值 `0` 是空格，`k` 引用 `tiles[k - 1]`，越界引用显式报错；
//! - 层按声明顺序自下而上叠加，图块里的索引 `0` 透明，上层非零像素覆盖下层；
//! - 编辑期停留在索引域，整数倍率与 RGBA 展开只发生在导出边界。

use media_image::Bitmap;
use media_types::Error;

use crate::{canvas::PixelCanvas, palette::Palette, sheet::MAX_SHEET_PIXELS, spec::PixelOp};

/// 场景导出面积上限（像素），与精灵表共用同一份预算。
pub const MAX_SCENE_PIXELS: usize = MAX_SHEET_PIXELS;

/// 一个可复用的图块：格子尺寸就是画布尺寸，内容由有序操作重放得到。
#[derive(Clone, Debug, data_model::FromData)]
pub struct TileDef {
    /// 按顺序回放的操作，越界坐标按工具合同静默忽略。
    #[serde(default)]
    pub ops: Vec<PixelOp>,
}

/// 一层按格子摆放的图块引用，行优先。
#[derive(Clone, Debug, data_model::FromData)]
pub struct TileLayer {
    /// 行优先的格子值：`0` 空格，`k` 引用 `tiles[k - 1]`。
    pub tiles: Vec<u32>,
}

/// 一整张场景：格子尺寸、网格、可选倍率与调色板、图块库与按顺序叠加的层。
#[derive(Clone, Debug, data_model::FromData)]
#[serde(rename_all = "camelCase")]
pub struct SceneSpec {
    /// 单个图块的宽（索引像素）。
    pub tile_width: u32,
    /// 单个图块的高（索引像素）。
    pub tile_height: u32,
    /// 横向格子数，零被拒绝。
    pub columns: u32,
    /// 纵向格子数，零被拒绝。
    pub rows: u32,
    /// 统一的最邻近导出倍率；缺省为 1，小于 1 按 1 处理。
    #[serde(default)]
    pub scale: Option<u32>,
    /// 全场景共用的调色板；空表示默认十六色。
    #[serde(default)]
    pub palette: Vec<String>,
    /// 图块库，格子值从 1 开始引用。
    #[serde(default)]
    pub tiles: Vec<TileDef>,
    /// 按声明顺序自下而上叠加的层。
    #[serde(default)]
    pub layers: Vec<TileLayer>,
}

/// 渲染完成的场景：位图加网格事实。
#[derive(Clone, Debug)]
pub struct Scene {
    /// 整张场景的 RGBA 位图。
    pub bitmap: Bitmap,
    /// 横向格子数。
    pub columns: u32,
    /// 纵向格子数。
    pub rows: u32,
    /// 单个格子的导出宽（已含倍率）。
    pub tile_width: u32,
    /// 单个格子的导出高（已含倍率）。
    pub tile_height: u32,
    /// 图块库大小。
    pub tiles: usize,
    /// 层数。
    pub layers: usize,
}

impl Scene {
    /// 格子总数 `columns * rows`。
    #[must_use]
    pub fn cells(&self) -> usize {
        self.columns as usize * self.rows as usize
    }
}

/// 把图块场景排版成一张位图。
///
/// # Errors
/// 零行零列、层格子数不等于网格、图块引用越界、面积或倍率溢出、不可读颜色，
/// 都是 `invalid_input`。
pub fn render_scene(spec: &SceneSpec) -> Result<Scene, Error> {
    if spec.columns == 0 || spec.rows == 0 {
        return Err(Error::invalid_input(format!("a scene needs at least one column and one row, got {}x{}", spec.columns, spec.rows)));
    }
    let cells = (spec.columns as usize)
        .checked_mul(spec.rows as usize)
        .ok_or_else(|| Error::invalid_input(format!("scene grid {}x{} overflows", spec.columns, spec.rows)))?;
    let tile_width = spec.tile_width.max(1);
    let tile_height = spec.tile_height.max(1);
    let width = spec
        .columns
        .checked_mul(tile_width)
        .ok_or_else(|| Error::invalid_input(format!("scene width overflows {} x {tile_width}", spec.columns)))?;
    let height = spec
        .rows
        .checked_mul(tile_height)
        .ok_or_else(|| Error::invalid_input(format!("scene height overflows {} x {tile_height}", spec.rows)))?;
    check_scene_area(width, height)?;

    // 图块只在索引域各栅格化一次，之后每个格子都是拷贝。
    let mut rasters = Vec::with_capacity(spec.tiles.len());
    for tile in &spec.tiles {
        let mut canvas = PixelCanvas::new(spec.tile_width, spec.tile_height);
        for op in &tile.ops {
            op.apply(&mut canvas);
        }
        rasters.push(canvas);
    }

    let mut canvas = PixelCanvas::new(width, height);
    for (index, layer) in spec.layers.iter().enumerate() {
        if layer.tiles.len() != cells {
            return Err(Error::invalid_input(format!(
                "scene layer {index} has {} cells but the {}x{} grid needs {cells}",
                layer.tiles.len(),
                spec.columns,
                spec.rows
            )));
        }
        for (cell, reference) in layer.tiles.iter().enumerate() {
            if *reference == 0 {
                continue;
            }
            let tile = rasters.get(*reference as usize - 1).ok_or_else(|| {
                Error::invalid_input(format!(
                    "scene layer {index} cell {cell} references tile {reference} but only {} tiles exist",
                    spec.tiles.len()
                ))
            })?;
            let origin_x = (cell as u32 % spec.columns) * tile_width;
            let origin_y = (cell as u32 / spec.columns) * tile_height;
            for y in 0..tile_height {
                for x in 0..tile_width {
                    let value = tile.get(x, y);
                    // 索引 0 是透明，上层只覆盖真正上色的像素。
                    if value != 0 {
                        canvas.set(origin_x + x, origin_y + y, value);
                    }
                }
            }
        }
    }

    let factor = spec.scale.unwrap_or(1).max(1);
    let exported_width =
        width.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("scene scale {factor} overflows {width}x{height}")))?;
    let exported_height =
        height.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("scene scale {factor} overflows {width}x{height}")))?;
    check_scene_area(exported_width, exported_height)?;
    let palette = if spec.palette.is_empty() { Palette::default() } else { Palette::from_hex(&spec.palette)? };
    let bitmap = canvas.scale(factor).to_bitmap(&palette);

    Ok(Scene {
        bitmap,
        columns: spec.columns,
        rows: spec.rows,
        tile_width: tile_width * factor,
        tile_height: tile_height * factor,
        tiles: spec.tiles.len(),
        layers: spec.layers.len(),
    })
}

fn check_scene_area(width: u32, height: u32) -> Result<(), Error> {
    let area =
        (width as usize).checked_mul(height as usize).ok_or_else(|| Error::invalid_input(format!("scene area {width}x{height} overflows")))?;
    if area > MAX_SCENE_PIXELS {
        return Err(Error::invalid_input(format!("scene area {area} exceeds the {MAX_SCENE_PIXELS} pixel budget")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_model::FromData;

    fn try_parse<T: FromData>(json: &str) -> Result<T, data_model::DataError> {
        let value = data_text_json::data::parse_data(json)?;
        T::from_data(&value)
    }

    fn pixel_op(x: u32, y: u32, index: u8) -> PixelOp {
        PixelOp::Pixel { x, y, index }
    }

    fn fill_tile(index: u8) -> TileDef {
        TileDef { ops: vec![PixelOp::Rect { at: [0, 0], size: [2, 2], index, filled: true }] }
    }

    fn scene(tiles: Vec<TileDef>, layers: Vec<Vec<u32>>) -> SceneSpec {
        SceneSpec {
            tile_width: 2,
            tile_height: 2,
            columns: 2,
            rows: 1,
            scale: None,
            palette: vec!["#00000000".into(), "#ff0000".into(), "#0000ff".into()],
            tiles,
            layers: layers.into_iter().map(|tiles| TileLayer { tiles }).collect(),
        }
    }

    fn pixel(bitmap: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * bitmap.width + x) as usize) * 4;
        bitmap.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn layers_stack_bottom_up_and_let_index_zero_show_through() {
        let base = fill_tile(1);
        let highlight = TileDef { ops: vec![pixel_op(0, 0, 2)] };
        let rendered = render_scene(&scene(vec![base, highlight], vec![vec![1, 1], vec![2, 0]])).unwrap();
        assert_eq!((rendered.bitmap.width, rendered.bitmap.height), (4, 2));
        assert_eq!(pixel(&rendered.bitmap, 0, 0), [0, 0, 255, 255], "上层非零像素盖住下层");
        assert_eq!(pixel(&rendered.bitmap, 1, 1), [255, 0, 0, 255], "上层的索引 0 透出下层");
        assert_eq!(pixel(&rendered.bitmap, 3, 0), [255, 0, 0, 255], "空格位保留基础层");
        assert_eq!((rendered.tiles, rendered.layers, rendered.cells()), (2, 2, 2));
        assert_eq!((rendered.tile_width, rendered.tile_height), (2, 2));
    }

    #[test]
    fn one_tile_lands_identically_in_every_cell() {
        let rendered = render_scene(&scene(vec![fill_tile(1)], vec![vec![1, 1]])).unwrap();
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(pixel(&rendered.bitmap, x, y), pixel(&rendered.bitmap, x + 2, y), "同一图块复制到第二格");
            }
        }
        // 图块之间不串内容：第二个图块只有一笔像素。
        let rendered = render_scene(&scene(vec![fill_tile(1), TileDef { ops: vec![pixel_op(1, 1, 2)] }], vec![vec![1, 2]])).unwrap();
        assert_eq!(pixel(&rendered.bitmap, 1, 1), [255, 0, 0, 255], "第一格仍全是基础图块");
        assert_eq!(pixel(&rendered.bitmap, 3, 1), [0, 0, 255, 255], "第二格只有那一笔");
        assert_eq!(pixel(&rendered.bitmap, 2, 0), [0, 0, 0, 0], "没有图块的位置保持透明");
    }

    #[test]
    fn an_upper_layer_replaces_the_lower_index() {
        let rendered = render_scene(&scene(vec![fill_tile(1), fill_tile(2)], vec![vec![1, 0], vec![0, 2]])).unwrap();
        assert_eq!(pixel(&rendered.bitmap, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&rendered.bitmap, 2, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn layer_lengths_and_tile_references_are_checked() {
        let short = render_scene(&scene(vec![fill_tile(1)], vec![vec![1]])).unwrap_err();
        assert!(short.message.contains("1 cells"), "{short}");
        let long = render_scene(&scene(vec![fill_tile(1)], vec![vec![1, 1, 1]])).unwrap_err();
        assert!(long.message.contains("3 cells"), "{long}");
        let missing = render_scene(&scene(vec![fill_tile(1)], vec![vec![1, 2]])).unwrap_err();
        assert!(missing.message.contains("references tile 2"), "{missing}");
    }

    #[test]
    fn a_scene_needs_a_grid_and_readable_colours() {
        let mut empty = scene(Vec::new(), Vec::new());
        empty.columns = 0;
        assert!(render_scene(&empty).unwrap_err().message.contains("at least one column"));
        let mut palette = scene(vec![fill_tile(1)], vec![vec![1, 1]]);
        palette.palette = vec!["#nope".into()];
        let unreadable = render_scene(&palette).unwrap_err();
        assert!(unreadable.message.contains("colour"), "{unreadable}");
        let mut scale = scene(vec![fill_tile(1)], vec![vec![1, 1]]);
        scale.scale = Some(u32::MAX);
        assert!(render_scene(&scale).unwrap_err().message.contains("overflows"));
        // 没有层的场景仍有尺寸，导出全透明。
        let bare = render_scene(&scene(Vec::new(), Vec::new())).unwrap();
        assert_eq!((bare.bitmap.width, bare.bitmap.height), (4, 2));
        assert_eq!(pixel(&bare.bitmap, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn the_wire_uses_camel_case_cell_fields() {
        let json = r#"{"tileWidth": 1, "tileHeight": 1, "columns": 1, "rows": 1, "layers": [{"tiles": [0]}]}"#;
        let spec: SceneSpec = try_parse(json).unwrap();
        assert_eq!((spec.tile_width, spec.tile_height, spec.columns, spec.rows), (1, 1, 1, 1));
        let snake = json.replace("\"tileWidth\"", "\"tile_width\"");
        assert!(try_parse::<SceneSpec>(&snake).is_err(), "只认驼峰，不做双读");
    }

    #[test]
    fn the_scale_blows_up_the_export_by_whole_pixels() {
        let mut spec = scene(vec![fill_tile(1)], vec![vec![1, 0]]);
        spec.scale = Some(3);
        let rendered = render_scene(&spec).unwrap();
        assert_eq!((rendered.bitmap.width, rendered.bitmap.height), (12, 6));
        assert_eq!((rendered.tile_width, rendered.tile_height), (6, 6));
        for y in 0..6 {
            for x in 0..6 {
                assert_eq!(pixel(&rendered.bitmap, x, y), [255, 0, 0, 255], "({x}, {y})");
            }
        }
        assert_eq!(pixel(&rendered.bitmap, 6, 0), [0, 0, 0, 0], "第二格是空的");
    }
}
