//! 可撤销的显影历史：一串配方步骤加一个游标。
//!
//! 历史是非破坏式的：每一步都只是一份配方，撤销与重做只是移动游标，重新
//! 求值时从源图开始按游标之前的步骤依次应用。合同：
//!
//! - `steps` 保留全部步骤（含被撤销的），`cursor` 是已生效的步数，
//!   必须落在 `0..=steps.len()`；
//! - 在撤销状态下写入新步骤会丢掉游标之后的重做分支，这是编辑器的常规语义；
//! - 同一份历史作用于同一帧必得同一像素，序列化后逐字节可往返。

use data_model::FromData;
use media_image::Frame;
use media_types::Error;

use crate::develop::Adjustments;

/// 一份可撤销的显影历史。
#[derive(Clone, Debug, Default, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct DevelopHistory {
    /// 全部步骤，旧到新，含被撤销的分支。
    #[serde(default)]
    steps: Vec<Adjustments>,
    /// 已生效的步数，`0..=steps.len()`。
    #[serde(default)]
    cursor: usize,
}

impl DevelopHistory {
    /// 空历史：游标为零，没有任何步骤生效。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 总步数，含被撤销的分支。
    #[must_use]
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// 是否有任何步骤（含被撤销的）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// 已生效的步数。
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// 正在生效的步骤，旧到新。
    #[must_use]
    pub fn applied(&self) -> &[Adjustments] {
        &self.steps[..self.cursor]
    }

    /// 追加一步：先丢掉游标之后的重做分支，再把游标推进一格。
    pub fn push(&mut self, step: Adjustments) {
        self.steps.truncate(self.cursor);
        self.steps.push(step);
        self.cursor += 1;
    }

    /// 撤销一步；已经到头时返回 `false` 且历史不变。
    pub fn undo(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    /// 重做一步；没有重做分支时返回 `false` 且历史不变。
    pub fn redo(&mut self) -> bool {
        if self.cursor >= self.steps.len() {
            return false;
        }
        self.cursor += 1;
        true
    }

    /// 把正在生效的步骤依次应用到帧上。
    pub fn apply(&self, frame: &mut Frame) {
        for step in self.applied() {
            step.apply(frame);
        }
    }

    /// 历史 JSON。
    ///
    /// # Errors
    /// 序列化失败（只可能来自宿主注入的非法浮点）是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        data_text_json::data::to_json_string(&data_model::ToData::to_data(self))
            .map_err(|error| Error::invalid_input(format!("develop history json: {error}")))
    }

    /// 读回历史 JSON；游标越界是显式错误。
    ///
    /// # Errors
    /// 形状不符或 `cursor` 超过 `steps` 长度，都是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(json)
            .map_err(|error| Error::invalid_input(format!("develop history json: {error}")))?;
        let history = Self::from_data(&value)
            .map_err(|error| Error::invalid_input(format!("develop history json: {error}")))?;
        history.validate()?;
        Ok(history)
    }

    /// 游标必须落在步骤范围里。
    ///
    /// # Errors
    /// 越界是 `invalid_input`。
    pub fn validate(&self) -> Result<(), Error> {
        if self.cursor > self.steps.len() {
            return Err(Error::invalid_input(format!(
                "develop history cursor {} is beyond the {} stored steps",
                self.cursor,
                self.steps.len()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exposure(stops: f32) -> Adjustments {
        Adjustments { exposure: stops, ..Adjustments::default() }
    }

    fn grey(value: u8) -> Frame {
        let mut frame = Frame::new(2, 1);
        frame.pixels.copy_from_slice(&[value, value, value, 255, value, value, value, 255]);
        frame
    }

    #[test]
    fn pushing_truncates_the_redo_branch_and_moves_the_cursor() {
        let mut history = DevelopHistory::new();
        assert!(history.is_empty());
        history.push(exposure(1.0));
        history.push(exposure(2.0));
        assert_eq!((history.len(), history.cursor()), (2, 2));
        assert!(history.undo());
        assert_eq!(history.cursor(), 1);
        history.push(exposure(-1.0));
        assert_eq!(history.len(), 2, "重做分支被丢掉");
        assert_eq!(history.applied()[1].exposure, -1.0);
    }

    #[test]
    fn undo_and_redo_stop_at_the_ends() {
        let mut history = DevelopHistory::new();
        assert!(!history.undo(), "空历史不能撤销");
        history.push(exposure(1.0));
        assert!(!history.redo(), "没有重做分支");
        assert!(history.undo());
        assert!(history.redo());
        assert!(!history.redo());
    }

    #[test]
    fn the_applied_steps_are_what_the_frame_gets() {
        let mut history = DevelopHistory::new();
        history.push(exposure(1.0));
        history.push(Adjustments { contrast: 0.5, ..Adjustments::default() });
        let mut from_history = grey(96);
        history.apply(&mut from_history);

        let mut manual = grey(96);
        for step in history.applied() {
            step.apply(&mut manual);
        }
        assert_eq!(from_history.pixels, manual.pixels);

        history.undo();
        let mut undone = grey(96);
        history.apply(&mut undone);
        let mut only_first = grey(96);
        exposure(1.0).apply(&mut only_first);
        assert_eq!(undone.pixels, only_first.pixels, "撤销后只剩第一步");
        assert_ne!(undone.pixels, manual.pixels, "撤销确实改变了结果");
    }

    #[test]
    fn an_empty_history_is_the_identity() {
        let history = DevelopHistory::new();
        let mut frame = grey(77);
        let before = frame.pixels.clone();
        history.apply(&mut frame);
        assert_eq!(frame.pixels, before);
    }

    #[test]
    fn the_wire_round_trips_and_rejects_a_cursor_beyond_the_steps() {
        let mut history = DevelopHistory::new();
        history.push(exposure(1.0));
        history.push(Adjustments { space: crate::develop::DevelopSpace::Linear, ..exposure(0.5) });
        history.undo();
        let json = history.to_json().unwrap();
        let parsed = DevelopHistory::from_json(&json).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed.cursor(), 1);
        assert_eq!(parsed.to_json().unwrap(), json, "序列化是确定性的");

        let error = DevelopHistory::from_json(r#"{"steps":[],"cursor":2}"#).unwrap_err();
        assert!(error.message.contains("cursor 2"), "{error}");
        assert!(DevelopHistory::from_json(r#"{"steps":[],"cursor":0}"#).is_ok());
    }
}
