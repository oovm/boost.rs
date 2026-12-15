//! 跨页排版：把左右两页并排放在一张画布上，中间留装订留白。
//!
//! 跨页不缩放页面：两页都按文档声明的原始尺寸绘制，画布宽度是
//! `2 × 页宽 + gutter`。右页可以缺省，表示只有左页的半个跨页——空白的一半
//! 仍是画布的一部分，装订位置不会因此移动。页序、留白与画布尺寸都在这里
//! 决定；绘制仍由 `media.render` 的 layout 导出按页面计划完成。

use geometry::Rgba;
use media_types::Error;

use crate::model::ComicDoc;

/// 未声明留白时的默认装订留白（像素）。
pub const DEFAULT_SPREAD_GUTTER: u32 = 24;

/// 跨页里的一页：文档页索引与它在画布上的左上角横坐标。
#[derive(Clone, Debug, PartialEq)]
pub struct SpreadPage {
    /// `ComicDoc.pages` 的下标。
    pub page: usize,
    /// 画布横坐标；纵坐标固定为零。
    pub x: u32,
}

/// 一张跨页的可绘制计划。
#[derive(Clone, Debug, PartialEq)]
pub struct SpreadPlan {
    /// 画布宽：`2 × 页宽 + gutter`。
    pub width: u32,
    /// 画布高：与单页一致。
    pub height: u32,
    /// 画布背景，也是装订留白的颜色。
    pub background: Rgba,
    /// 实际放置的页面，按从左到右排列。
    pub pages: Vec<SpreadPage>,
    /// 两页之间的留白。
    pub gutter: u32,
}

/// 排出一张跨页。左页必须是已声明的页面；右页缺省表示只有左页。
///
/// # Errors
/// 空文档、越界页号、左右页相同或画布宽度溢出，都是 `invalid_input`。
pub fn spread_plan(comic: &ComicDoc, left: usize, right: Option<usize>, gutter: u32) -> Result<SpreadPlan, Error> {
    if comic.pages.is_empty() {
        return Err(Error::invalid_input("a spread needs at least one page"));
    }
    if left >= comic.pages.len() {
        return Err(Error::invalid_input(format!("no page {left} for the left half")));
    }
    if let Some(right) = right {
        if right >= comic.pages.len() {
            return Err(Error::invalid_input(format!("no page {right} for the right half")));
        }
        if right == left {
            return Err(Error::invalid_input(format!("page {left} cannot face itself")));
        }
    }
    let width = comic
        .width
        .checked_mul(2)
        .and_then(|width| width.checked_add(gutter))
        .ok_or_else(|| Error::invalid_input("spread width overflows the pixel clock"))?;
    let right_x = comic
        .width
        .checked_add(gutter)
        .ok_or_else(|| Error::invalid_input("spread gutter overflows the page width"))?;
    let mut pages = vec![SpreadPage { page: left, x: 0 }];
    if let Some(right) = right {
        pages.push(SpreadPage { page: right, x: right_x });
    }
    Ok(SpreadPlan { width, height: comic.height, background: comic.background, pages, gutter })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ComicDoc;

    fn comic(pages: usize) -> ComicDoc {
        let mut comic = ComicDoc::new(200, 300, Rgba([250, 250, 250, 255]));
        for _ in 0..pages {
            comic.add_page();
        }
        comic
    }

    #[test]
    fn a_spread_keeps_native_page_size_and_one_gutter() {
        let plan = spread_plan(&comic(3), 0, Some(1), 20).unwrap();
        assert_eq!((plan.width, plan.height), (420, 300));
        assert_eq!(plan.gutter, 20);
        assert_eq!(plan.pages, vec![SpreadPage { page: 0, x: 0 }, SpreadPage { page: 1, x: 220 }]);
    }

    #[test]
    fn a_single_page_still_reserves_the_facing_half() {
        let plan = spread_plan(&comic(2), 1, None, 20).unwrap();
        assert_eq!(plan.width, 420);
        assert_eq!(plan.pages, vec![SpreadPage { page: 1, x: 0 }]);
    }

    #[test]
    fn invalid_spreads_are_explicit() {
        let empty = ComicDoc::new(200, 300, Rgba([0, 0, 0, 255]));
        assert!(spread_plan(&empty, 0, None, 0).unwrap_err().message.contains("at least one"));
        let comic = comic(2);
        assert!(spread_plan(&comic, 2, None, 0).unwrap_err().message.contains("left half"));
        assert!(spread_plan(&comic, 0, Some(2), 0).unwrap_err().message.contains("right half"));
        assert!(spread_plan(&comic, 0, Some(0), 0).unwrap_err().message.contains("face itself"));
    }

    #[test]
    fn an_overflowing_gutter_is_rejected() {
        let mut comic = comic(1);
        comic.width = u32::MAX;
        let error = spread_plan(&comic, 0, None, 1).unwrap_err();
        assert!(error.message.contains("overflows"), "{error}");
    }
}
