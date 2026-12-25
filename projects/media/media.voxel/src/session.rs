//! 驻留体素会话（54 · A4/A5/A7/A8）。
//!
//! [`VoxelSession`] 把体素场景、贡献表、显式演化、观察票据与撤销历史接到
//! 同一个驻留提交者上：`open → plan/apply → observe → pick → undo → save →
//! reopen → close`。关闭后旧快照、旧票据、拾取、导出与保存都稳定失败。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use geometry::Rgba;
use media_semantics::{
    BackendSpec, CameraSnapshot, Evolution, EvolutionStep, ImpactSet, ObservationRequest,
    ObservationSession, ObservationTicket, Observed, RunState, TimeCheckpoint, ViewSpec,
};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::assembly::VoxelScene;
use crate::input::VoxelSpec;
use crate::mesh::VoxelGrid;
use crate::patches::VoxelPatches;
use crate::preview::{VoxelPreview, preview};
use crate::shade::Shading;

fn closed(message: &str) -> Error {
    Error::invalid_input(format!("closed: {message}"))
}

fn semantics_error(error: media_semantics::SemanticsError) -> Error {
    Error::invalid_input(format!("session: {:?}: {}", error.code(), error.message()))
}

/// 可保存的体素文档：场景、贡献、演化与修订。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoxelDocument {
    /// 文档修订。
    pub revision: u32,
    /// 领域场景与中立身份。
    pub scene: VoxelScene,
    /// 贡献记录。
    pub patches: VoxelPatches,
    /// 显式运行状态时间线。
    pub evolution: Evolution,
}

#[derive(Clone)]
struct VoxelState {
    scene: VoxelScene,
    patches: VoxelPatches,
}

/// 一次提交的结果：新修订与真实影响集。
#[derive(Clone, Debug)]
pub struct VoxelCommit<R> {
    /// 闭包结果。
    pub result: R,
    /// 新修订。
    pub revision: u32,
    /// 受影响的体素目标/通道。
    pub impact: ImpactSet,
}

/// 驻留会话内的不可变快照；关闭后读取失败。
pub struct VoxelPin {
    revision: u32,
    scene: Arc<VoxelScene>,
    patches: Arc<VoxelPatches>,
    gate: Arc<AtomicBool>,
    disposed: Arc<AtomicBool>,
}

impl VoxelPin {
    fn check_open(&self) -> Result<(), Error> {
        if self.disposed.load(Ordering::Acquire) {
            return Err(closed("the snapshot was disposed"));
        }
        if self.gate.load(Ordering::Acquire) {
            return Err(closed("the session was closed"));
        }
        Ok(())
    }

    /// 快照固定时的修订。
    ///
    /// # Errors
    /// 会话已关闭或快照已释放时返回 `closed`。
    pub fn revision(&self) -> Result<u32, Error> {
        self.check_open()?;
        Ok(self.revision)
    }

    /// 快照固定的场景。
    ///
    /// # Errors
    /// 会话已关闭或快照已释放时返回 `closed`。
    pub fn read_scene(&self) -> Result<&VoxelScene, Error> {
        self.check_open()?;
        Ok(&self.scene)
    }

    /// 快照固定的场景与贡献表。
    ///
    /// # Errors
    /// 会话已关闭或快照已释放时返回 `closed`。
    pub fn read(&self) -> Result<(&VoxelScene, &VoxelPatches), Error> {
        self.check_open()?;
        Ok((&self.scene, &self.patches))
    }

    /// 释放快照；后续读取失败。
    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::Release);
    }
}

/// 一次拾取结果，绑定到观察票据固定的修订。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxelPick {
    /// 命中的格坐标。
    pub cell: [i32; 3],
    /// 命中的颜色。
    pub color: Rgba,
    /// 票据固定的文档修订。
    pub revision: u32,
}

/// 驻留体素会话。
pub struct VoxelSession {
    gate: Arc<AtomicBool>,
    state: Option<VoxelState>,
    revision: u32,
    undo_branches: Vec<VoxelState>,
    cursor: usize,
    evolution: Evolution,
    observation: ObservationSession,
}

impl VoxelSession {
    /// 从线格式打开会话，修订为零。
    ///
    /// # Errors
    /// 场景身份非法时返回 `invalid_input`。
    pub fn open(spec: VoxelSpec) -> Result<Self, Error> {
        let scene = VoxelScene::open(spec)?;
        let patches = VoxelPatches::new("work/default")?;
        Ok(Self {
            gate: Arc::new(AtomicBool::new(false)),
            state: Some(VoxelState { scene: scene.clone(), patches: patches.clone() }),
            revision: 0,
            undo_branches: vec![VoxelState { scene, patches }],
            cursor: 0,
            evolution: Evolution::new(RunState::initial()),
            observation: ObservationSession::new(0),
        })
    }

    /// 从保存文本重开；撤销分支为空。
    ///
    /// # Errors
    /// 文本不是合法体素文档时返回 `invalid_input`。
    pub fn open_text(text: &str) -> Result<Self, Error> {
        let document: VoxelDocument =
            serde_json::from_str(text).map_err(|error| Error::invalid_input(format!("session open: {error}")))?;
        let state = VoxelState { scene: document.scene, patches: document.patches };
        Ok(Self {
            gate: Arc::new(AtomicBool::new(false)),
            state: Some(state.clone()),
            revision: document.revision,
            undo_branches: vec![state],
            cursor: 0,
            evolution: document.evolution,
            observation: ObservationSession::new(document.revision),
        })
    }

    /// 当前修订。
    ///
    /// # Errors
    /// 关闭后返回 `closed`。
    pub fn revision(&self) -> Result<u32, Error> {
        self.state()?;
        Ok(self.revision)
    }

    /// 会话是否仍打开。
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.state.is_some() && !self.gate.load(Ordering::Acquire)
    }

    fn state(&self) -> Result<&VoxelState, Error> {
        if !self.is_open() {
            return Err(closed("the session was closed"));
        }
        self.state.as_ref().ok_or_else(|| closed("the session was closed"))
    }

    /// 关闭会话；旧快照、票据、拾取、导出与保存全部失败。
    pub fn close(&mut self) {
        self.gate.store(true, Ordering::Release);
        self.observation.close();
        self.state = None;
        self.undo_branches.clear();
    }

    /// 固定当前修订与内容为不可变快照。
    ///
    /// # Errors
    /// 关闭后返回 `closed`。
    pub fn snapshot(&self) -> Result<VoxelPin, Error> {
        let state = self.state()?;
        Ok(VoxelPin {
            revision: self.revision,
            scene: Arc::new(state.scene.clone()),
            patches: Arc::new(state.patches.clone()),
            gate: Arc::clone(&self.gate),
            disposed: Arc::new(AtomicBool::new(false)),
        })
    }

    /// 显式推进运行状态（时间或权重）；不修改文档修订。
    ///
    /// # Errors
    /// 会话关闭或步骤非法（时间回退、通道为空、值非有限）时拒绝。
    pub fn advance_evolution(&mut self, step: EvolutionStep) -> Result<&RunState, Error> {
        self.state()?;
        self.evolution.advance(step).map_err(semantics_error)
    }

    /// 撤销一步运行状态推进。
    ///
    /// # Errors
    /// 会话关闭时返回 `closed`。
    pub fn undo_evolution(&mut self) -> Result<bool, Error> {
        self.state()?;
        Ok(self.evolution.undo())
    }

    /// 重做一步运行状态推进。
    ///
    /// # Errors
    /// 会话关闭时返回 `closed`。
    pub fn redo_evolution(&mut self) -> Result<bool, Error> {
        self.state()?;
        Ok(self.evolution.redo())
    }

    /// 当前运行状态（纯读，不推进）。
    ///
    /// # Errors
    /// 会话关闭时返回 `closed`。
    pub fn run_state(&self) -> Result<&RunState, Error> {
        self.state()?;
        Ok(self.evolution.observe())
    }

    /// 运行一次原子提交：失败不改变修订、内容或历史。
    ///
    /// # Errors
    /// 关闭、陈旧修订或闭包失败时拒绝。
    pub fn apply<R>(
        &mut self,
        base: Option<u32>,
        run: impl FnOnce(&mut VoxelScene, &mut VoxelPatches) -> Result<R, Error>,
    ) -> Result<VoxelCommit<R>, Error> {
        self.state()?;
        if let Some(base) = base
            && base != self.revision
        {
            return Err(Error::invalid_input(format!(
                "stale_revision: session is at revision {}, the call was based on {base}",
                self.revision
            )));
        }
        let current = self.state.as_ref().ok_or_else(|| closed("the session was closed"))?;
        let mut scene = current.scene.clone();
        let mut patches = current.patches.clone();
        let result = run(&mut scene, &mut patches)?;
        let mut impact = patches.diff(&current.patches);
        if scene != current.scene {
            let scene_target = media_semantics::TargetKey::try_new(format!("{}/scene", current.patches.scope()))
                .map_err(semantics_error)?;
            let channel = media_semantics::ChannelKey::try_new("voxel.scene").map_err(semantics_error)?;
            impact.record(scene_target, channel);
        }
        let next_revision = self.revision + 1;
        let next = VoxelState { scene, patches };
        self.undo_branches.truncate(self.cursor + 1);
        self.undo_branches.push(next.clone());
        self.cursor = self.undo_branches.len() - 1;
        self.state = Some(next);
        self.revision = next_revision;
        self.observation.advance(next_revision).map_err(semantics_error)?;
        Ok(VoxelCommit { result, revision: next_revision, impact })
    }

    /// 撤销上一次已接受的提交，并声明新修订。
    ///
    /// # Errors
    /// 关闭、陈旧修订或没有可撤销提交时拒绝。
    pub fn undo(&mut self, base: Option<u32>) -> Result<u32, Error> {
        self.state()?;
        if let Some(base) = base
            && base != self.revision
        {
            return Err(Error::invalid_input(format!(
                "stale_revision: session is at revision {}, the call was based on {base}",
                self.revision
            )));
        }
        if self.cursor == 0 {
            return Err(Error::invalid_input("session: there is no batch to undo"));
        }
        self.restore(self.cursor - 1)
    }

    /// 重做一次被撤销的提交，并声明新修订。
    ///
    /// # Errors
    /// 关闭、陈旧修订或没有可重做提交时拒绝。
    pub fn redo(&mut self, base: Option<u32>) -> Result<u32, Error> {
        self.state()?;
        if let Some(base) = base
            && base != self.revision
        {
            return Err(Error::invalid_input(format!(
                "stale_revision: session is at revision {}, the call was based on {base}",
                self.revision
            )));
        }
        if self.cursor + 1 >= self.undo_branches.len() {
            return Err(Error::invalid_input("session: there is no undone batch to redo"));
        }
        self.restore(self.cursor + 1)
    }

    fn restore(&mut self, cursor: usize) -> Result<u32, Error> {
        let target = self.undo_branches[cursor].clone();
        self.cursor = cursor;
        self.state = Some(target);
        self.revision += 1;
        let revision = self.revision;
        self.observation.advance(revision).map_err(semantics_error)?;
        Ok(revision)
    }

    /// 按显式时间检查点求值当前场景与贡献；纯观察，不推进状态。
    ///
    /// # Errors
    /// 会话关闭或场景/贡献求值失败时返回错误。
    pub fn grid_at(&self, time: TimeCheckpoint) -> Result<VoxelGrid, Error> {
        let state = self.state()?;
        let base = state.scene.grid_at(time.millis() as f32 / 1000.0)?;
        let (grid, _) = state.patches.apply(&base, &state.scene.materials)?;
        Ok(grid)
    }

    /// 按当前显式运行状态求值当前场景与贡献。
    ///
    /// # Errors
    /// 会话关闭或求值失败时返回错误。
    pub fn grid(&self) -> Result<VoxelGrid, Error> {
        let state = self.state()?;
        let base = state.scene.grid_for_state(self.evolution.observe())?;
        let (grid, _) = state.patches.apply(&base, &state.scene.materials)?;
        Ok(grid)
    }

    /// 发出观察票据；只固定输入，不修改修订或运行状态。
    ///
    /// # Errors
    /// 会话关闭或请求非法时返回错误。
    pub fn issue_ticket(&self, request: &ObservationRequest) -> Result<ObservationTicket, Error> {
        self.state()?;
        self.observation.issue(request).map_err(semantics_error)
    }

    /// 按票据通道输出体素预览；票据过期、通道不匹配或会话关闭时失败。
    ///
    /// # Errors
    /// 票据校验或场景求值失败时返回错误。
    pub fn observe_preview(
        &self,
        ticket: &ObservationTicket,
        width: u32,
        height: u32,
        background: Rgba,
        shading: Shading,
    ) -> Result<Observed<VoxelPreview>, Error> {
        self.state()?;
        self.observation.validate(ticket).map_err(semantics_error)?;
        let time = ticket.time.unwrap_or(TimeCheckpoint::zero());
        let grid = self.grid_at(time)?;
        let plan = preview(&grid, width, height, background, shading);
        let mut outputs = BTreeMap::new();
        outputs.insert("color".to_owned(), plan);
        self.observation.bind(ticket.clone(), outputs).map_err(semantics_error)
    }

    /// 按票据固定修订与时间拾取一格；与颜色观察共享同一张票据。
    ///
    /// # Errors
    /// 会话关闭、票据过期或求值失败时返回错误。
    pub fn pick(&self, ticket: &ObservationTicket, cell: [i32; 3]) -> Result<VoxelPick, Error> {
        self.state()?;
        self.observation.validate(ticket).map_err(semantics_error)?;
        let time = ticket.time.unwrap_or(TimeCheckpoint::zero());
        let grid = self.grid_at(time)?;
        let color = grid.get(cell).ok_or_else(|| Error::invalid_input(format!("session: cell [{}, {}, {}] is empty", cell[0], cell[1], cell[2])))?;
        Ok(VoxelPick { cell, color, revision: ticket.revision })
    }

    /// 保存为规范 JSON 文本。
    ///
    /// # Errors
    /// 会话关闭或序列化失败时返回错误。
    pub fn save(&self) -> Result<String, Error> {
        let state = self.state()?;
        let document = VoxelDocument {
            revision: self.revision,
            scene: state.scene.clone(),
            patches: state.patches.clone(),
            evolution: self.evolution.clone(),
        };
        serde_json::to_string(&document).map_err(|error| Error::invalid_input(format!("session save: {error}")))
    }
}

/// 默认观察请求：无时间、默认相机与视图、`color` 通道、CPU 后端。
#[must_use]
pub fn static_color_request() -> ObservationRequest {
    ObservationRequest {
        time: None,
        camera: CameraSnapshot::default(),
        view: ViewSpec::default(),
        channels: vec!["color".to_owned()],
        visible: Vec::new(),
        backend: BackendSpec::cpu(),
    }
}
