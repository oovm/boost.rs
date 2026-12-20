//! 后端路由：按声明为一次请求挑一个引擎，并把取舍理由完整留档。
//!
//! 「可替换引擎」不是「随便换一个能出声的」：替换只有在声明层面真的满足这次
//! 请求时才合法。本模块只做筛选，不做执行，也不做回退。
//!
//! 三条硬规则：
//!
//! - **不回退**：候选全部被拒就是错误，错误里带上每个候选的拒绝理由。绝不
//!   悄悄换一个便宜、快或「反正也能出声」的引擎。
//! - **顺序确定**：按调用方给出的顺序评估，第一个被接受的即被选中；不按价格、
//!   延迟或名称重排，所以同一份输入永远选出同一个引擎。
//! - **策略显式**：远端、桥接、计量计费与非官方接口默认全部禁止，调用方必须
//!   逐项写出来才放行；时间精度下限同样由调用方声明。

use media_types::Error;

use crate::backend::{BackendCapability, CostModel, Execution, Timing, VoiceRequest, check_request};

fn no_timing() -> Timing {
    Timing::None
}

/// 路由策略：哪些执行方式、计费方式与时间精度可以被选中。
///
/// 缺省全部禁止，这是刻意的：一份没有写策略的调用方不应该因为某个后端声明
/// 得比较宽松就顺带用上远端服务或计量计费。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoutePolicy {
    /// 允许选中远端服务，缺省不许。
    #[serde(default)]
    pub allow_remote: bool,
    /// 允许选中经子进程桥接的引擎，缺省不许。
    #[serde(default)]
    pub allow_bridged: bool,
    /// 允许选中按量计费的后端，缺省不许。
    #[serde(default)]
    pub allow_metered: bool,
    /// 允许选中非官方接口，缺省不许。
    #[serde(default)]
    pub allow_unofficial: bool,
    /// 要求的最低时间精度，缺省不要求。
    #[serde(default = "no_timing")]
    pub min_timing: Timing,
}

impl Default for RoutePolicy {
    fn default() -> Self {
        Self { allow_remote: false, allow_bridged: false, allow_metered: false, allow_unofficial: false, min_timing: Timing::None }
    }
}

/// 一个候选后端的评估结果。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouteCandidate {
    /// 后端 id。
    pub id: String,
    /// 是否可以被选中。
    pub accepted: bool,
    /// 拒绝理由；被接受时为 `None`。
    #[serde(default)]
    pub reason: Option<String>,
    /// 执行位置，宿主在选中前就能知道要联网还是要装运行时。
    pub execution: Execution,
    /// 计费方式。
    pub billing: CostModel,
    /// 时间精度。
    pub timing: Timing,
}

/// 一次路由的完整结果。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RouteReport {
    /// 按调用方顺序排列的候选评估，被拒的也留着。
    pub candidates: Vec<RouteCandidate>,
    /// 被选中的后端 id；全部被拒时为 `None`。
    #[serde(default)]
    pub selected: Option<String>,
}

impl RouteReport {
    /// 被拒绝的候选数。
    #[must_use]
    pub fn rejected(&self) -> usize {
        self.candidates.iter().filter(|candidate| !candidate.accepted).count()
    }

    /// 把每个被拒候选的理由拼成一段，供错误信息使用。
    #[must_use]
    pub fn refusals(&self) -> String {
        self.candidates
            .iter()
            .filter_map(|candidate| candidate.reason.as_deref().map(|reason| format!("`{}`: {reason}", candidate.id)))
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

/// 评估每个候选，选出第一个被接受的后端。
///
/// 不看策略之外的东西：请求本身的匹配由 [`check_request`] 判定，执行方式与计费
/// 由策略判定。声明非法（缺 id、缺版本、远端缺服务名等）在这里算作一次拒绝并
/// 给出理由，而不是让整次路由失败——一个写坏的候选不该拖累其余候选。
pub fn route(backends: &[BackendCapability], request: &VoiceRequest, policy: &RoutePolicy) -> Result<RouteReport, Error> {
    if backends.is_empty() {
        return Err(Error::invalid_input("routing needs at least one declared backend"));
    }
    // 同一个 id 出现两次会让「选中 id」指向两个不同引擎，这种候选表本身不可用。
    for (index, backend) in backends.iter().enumerate() {
        if backends[..index].iter().any(|earlier| earlier.id == backend.id) {
            return Err(Error::invalid_input(format!("backend id `{}` is declared twice", backend.id)));
        }
    }
    let mut candidates = Vec::with_capacity(backends.len());
    let mut selected = None;
    for backend in backends {
        let reason = refusal(backend, request, policy);
        if reason.is_none() && selected.is_none() {
            selected = Some(backend.id.clone());
        }
        candidates.push(RouteCandidate {
            id: backend.id.clone(),
            accepted: reason.is_none(),
            reason,
            execution: backend.execution.clone(),
            billing: backend.billing.clone(),
            timing: backend.timing,
        });
    }
    Ok(RouteReport { candidates, selected })
}

/// 路由并交出被选中的声明本体，调用方不再按 id 二次查找。
///
/// 一个候选都接不住时是 `unsupported`，消息里带着每个候选项的拒绝理由；这是
/// 唯一需要「换个引擎试试」的地方，而换哪个由调用方决定，本函数只报告。
pub fn pick<'a>(
    backends: &'a [BackendCapability],
    request: &VoiceRequest,
    policy: &RoutePolicy,
) -> Result<(&'a BackendCapability, RouteReport), Error> {
    let report = route(backends, request, policy)?;
    let selected = report.selected.as_deref().and_then(|id| backends.iter().find(|backend| backend.id == id));
    match selected {
        Some(backend) => Ok((backend, report)),
        None => Err(Error::unsupported(format!("no declared backend accepts this request: {}", report.refusals()))),
    }
}

/// 该候选为什么接不住这次请求；接得住时返回 `None`。
///
/// 顺序是先自证声明合法、再查请求匹配、最后查策略：前两类是后端自己的问题，
/// 后一类是调用方的选择，分开报出来才好定位。
fn refusal(backend: &BackendCapability, request: &VoiceRequest, policy: &RoutePolicy) -> Option<String> {
    if let Err(error) = backend.validate() {
        return Some(format!("declaration is invalid: {error}"));
    }
    if let Err(error) = check_request(backend, request) {
        return Some(error.to_string());
    }
    match &backend.execution {
        Execution::Local => {}
        Execution::Remote { service, unofficial } => {
            if !policy.allow_remote {
                return Some(format!("remote service `{service}` is not allowed by the routing policy"));
            }
            if *unofficial && !policy.allow_unofficial {
                return Some(format!("unofficial service `{service}` is not allowed by the routing policy"));
            }
        }
        Execution::Bridged { runtime } => {
            if !policy.allow_bridged {
                return Some(format!("bridged runtime `{runtime}` is not allowed by the routing policy"));
            }
        }
    }
    if let CostModel::Metered { unit } = &backend.billing {
        if !policy.allow_metered {
            return Some(format!("metered billing per `{unit}` is not allowed by the routing policy"));
        }
    }
    if backend.timing < policy.min_timing {
        return Some(format!("timing `{}` is below the required `{}`", timing_name(backend.timing), timing_name(policy.min_timing)));
    }
    None
}

/// 时间精度的声明拼写，与序列化名一致。
fn timing_name(timing: Timing) -> &'static str {
    match timing {
        Timing::None => "none",
        Timing::Sentence => "sentence",
        Timing::Word => "word",
        Timing::Phoneme => "phoneme",
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    use crate::backend::VoiceFeature;

    /// 本地共振峰引擎：歌唱与对齐，音素级时间。
    fn formant() -> BackendCapability {
        BackendCapability {
            id: "openvoice.formant".to_owned(),
            version: "1".to_owned(),
            features: vec![VoiceFeature::Svs, VoiceFeature::Align],
            languages: vec!["zh".to_owned()],
            voices: Vec::new(),
            rate: true,
            streaming: false,
            timing: Timing::Phoneme,
            execution: Execution::Local,
            billing: CostModel::Free,
        }
    }

    /// 远端朗读服务，只做 `tts`，词级时间。
    fn readaloud(unofficial: bool) -> BackendCapability {
        BackendCapability {
            id: "microsoft.readaloud".to_owned(),
            version: "1".to_owned(),
            features: vec![VoiceFeature::Tts],
            languages: Vec::new(),
            voices: Vec::new(),
            rate: true,
            streaming: false,
            timing: Timing::Word,
            execution: Execution::Remote { service: "microsoft-edge-readaloud".to_owned(), unofficial },
            billing: CostModel::Free,
        }
    }

    /// 远端歌声音擎：能力与本地引擎相同，只是跑在服务端。
    fn studio() -> BackendCapability {
        BackendCapability {
            id: "microsoft.studio".to_owned(),
            features: vec![VoiceFeature::Svs, VoiceFeature::Align],
            timing: Timing::Word,
            execution: Execution::Remote { service: "microsoft-studio".to_owned(), unofficial: false },
            ..formant()
        }
    }

    fn speech() -> VoiceRequest {
        VoiceRequest {
            feature: VoiceFeature::Tts,
            text: Some("先看这一帧".to_owned()),
            voice: None,
            language: None,
            speed: None,
            streaming: false,
            timing: true,
        }
    }

    fn singing() -> VoiceRequest {
        VoiceRequest {
            feature: VoiceFeature::Svs,
            text: None,
            voice: None,
            language: Some("zh".to_owned()),
            speed: None,
            streaming: false,
            timing: false,
        }
    }

    fn remote_policy() -> RoutePolicy {
        RoutePolicy { allow_remote: true, ..RoutePolicy::default() }
    }

    /// 缺省策略下本地引擎直接可用，能力相同的远端在同一张候选表里仍被拒。
    #[test]
    fn the_default_policy_only_accepts_local_engines() {
        let backends = [formant(), studio()];
        let report = route(&backends, &singing(), &RoutePolicy::default()).expect("routing");
        assert_eq!(report.selected.as_deref(), Some("openvoice.formant"));
        assert_eq!(report.rejected(), 1);
        let remote = &report.candidates[1];
        assert!(!remote.accepted);
        assert!(remote.reason.as_deref().expect("reason").contains("is not allowed by the routing policy"));
        let allowed = RoutePolicy { allow_remote: true, ..RoutePolicy::default() };
        assert_eq!(route(&backends, &singing(), &allowed).expect("routing").selected.as_deref(), Some("openvoice.formant"));
    }

    /// 远端要单独放行；放行后第一个被接受的候选就是朗读服务。
    #[test]
    fn a_remote_service_needs_an_explicit_opt_in() {
        let backends = [readaloud(false)];
        let refused = route(&backends, &speech(), &RoutePolicy::default()).expect("routing");
        assert_eq!(refused.selected, None);
        let allowed = route(&backends, &speech(), &remote_policy()).expect("routing");
        assert_eq!(allowed.selected.as_deref(), Some("microsoft.readaloud"));
        assert_eq!(allowed.rejected(), 0);
    }

    /// 非官方接口不能靠 `allow_remote` 顺带放行。
    #[test]
    fn an_unofficial_service_needs_its_own_opt_in() {
        let backends = [readaloud(true)];
        let refused = route(&backends, &speech(), &remote_policy()).expect("routing");
        let reason = refused.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.contains("unofficial service"), "{reason}");
        let policy = RoutePolicy { allow_unofficial: true, ..remote_policy() };
        assert_eq!(route(&backends, &speech(), &policy).expect("routing").selected.as_deref(), Some("microsoft.readaloud"));
    }

    /// 计量计费同样单独放行，理由里写出计价单位。
    #[test]
    fn metered_billing_needs_its_own_opt_in() {
        let mut backend = readaloud(false);
        backend.billing = CostModel::Metered { unit: "character".to_owned() };
        let refused = route(&[backend.clone()], &speech(), &remote_policy()).expect("routing");
        let reason = refused.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.contains("metered billing per `character`"), "{reason}");
        let policy = RoutePolicy { allow_metered: true, ..remote_policy() };
        assert_eq!(route(&[backend], &speech(), &policy).expect("routing").selected.as_deref(), Some("microsoft.readaloud"));
    }

    /// 桥接引擎需要声明运行时，也要策略放行。
    #[test]
    fn a_bridged_engine_needs_its_own_opt_in() {
        let mut backend = formant();
        backend.id = "thirdparty.bridge".to_owned();
        backend.execution = Execution::Bridged { runtime: "python>=3.10".to_owned() };
        let refused = route(&[backend.clone()], &singing(), &RoutePolicy::default()).expect("routing");
        let reason = refused.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.contains("bridged runtime `python>=3.10`"), "{reason}");
        let policy = RoutePolicy { allow_bridged: true, ..RoutePolicy::default() };
        assert_eq!(route(&[backend], &singing(), &policy).expect("routing").selected.as_deref(), Some("thirdparty.bridge"));
    }

    /// 未声明的能力按请求匹配拒绝，理由里带后端 id 与能力名。
    #[test]
    fn an_undeclared_feature_is_refused_with_the_backend_name() {
        let report = route(&[readaloud(false)], &singing(), &remote_policy()).expect("routing");
        let reason = report.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.contains("`microsoft.readaloud`"), "{reason}");
        assert!(reason.contains("`svs`"), "{reason}");
    }

    /// 第一个被接受的候选胜出，候选顺序保持调用方给出的顺序。
    #[test]
    fn the_first_accepted_backend_wins_and_order_is_kept() {
        let mut first = formant();
        first.id = "first".to_owned();
        let mut second = formant();
        second.id = "second".to_owned();
        let report = route(&[first, second], &singing(), &RoutePolicy::default()).expect("routing");
        assert_eq!(report.selected.as_deref(), Some("first"));
        assert!(report.candidates.iter().all(|candidate| candidate.accepted));
        assert_eq!(report.candidates[0].id, "first");
        assert_eq!(report.candidates[1].id, "second");
    }

    /// 时间精度下限：低于要求的一律拒绝，够用的照常接受。
    #[test]
    fn a_timing_floor_rejects_a_coarse_backend() {
        let mut coarse = formant();
        coarse.id = "coarse".to_owned();
        coarse.timing = Timing::Sentence;
        let policy = RoutePolicy { min_timing: Timing::Word, ..RoutePolicy::default() };
        let refused = route(&[coarse], &singing(), &policy).expect("routing");
        let reason = refused.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.contains("timing `sentence` is below the required `word`"), "{reason}");
        assert_eq!(route(&[formant()], &singing(), &policy).expect("routing").selected.as_deref(), Some("openvoice.formant"));
    }

    /// 拒绝理由写坏的声明算一次拒绝，不拖累其他候选。
    #[test]
    fn an_invalid_declaration_is_a_refusal_not_a_failure() {
        let mut broken = readaloud(false);
        broken.version = String::new();
        let report = route(&[broken, formant()], &singing(), &RoutePolicy::default()).expect("routing");
        assert_eq!(report.selected.as_deref(), Some("openvoice.formant"));
        let reason = report.candidates[0].reason.as_deref().expect("reason");
        assert!(reason.starts_with("declaration is invalid:"), "{reason}");
    }

    /// 全部被拒时 `pick` 报 `unsupported`，消息里列出每个候选的理由。
    #[test]
    fn picking_without_a_match_reports_every_refusal() {
        let error = pick(&[readaloud(false)], &speech(), &RoutePolicy::default()).expect_err("no candidate");
        assert_eq!(error.code(), "unsupported_platform");
        let message = error.to_string();
        assert!(message.contains("no declared backend accepts this request"), "{message}");
        assert!(message.contains("`microsoft.readaloud`"), "{message}");
    }

    /// 同一 id 出现两次的候选表本身不可用。
    #[test]
    fn the_same_id_twice_is_refused() {
        let error = route(&[formant(), formant()], &singing(), &RoutePolicy::default()).expect_err("duplicate id");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.to_string().contains("declared twice"));
    }

    /// 空候选表是显式错误，不是「没有可选项」的静默成功。
    #[test]
    fn an_empty_catalogue_is_refused() {
        let error = route(&[], &singing(), &RoutePolicy::default()).expect_err("empty catalogue");
        assert_eq!(error.code(), "invalid_input");
    }

    /// 策略与报告都能按声明拼写往返，宿主的 `camelCase` 映射只发生在绑定层。
    #[test]
    fn the_policy_and_report_round_trip_through_json() {
        let policy = RoutePolicy { allow_remote: true, min_timing: Timing::Word, ..RoutePolicy::default() };
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&policy)).expect("policy json");
        assert!(text.contains("\"allow_remote\":true"), "{text}");
        assert!(text.contains("\"min_timing\":\"word\""), "{text}");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        assert_eq!(<RoutePolicy as data_model::FromData>::from_data(&value).expect("policy back"), policy);
        let report = route(&[readaloud(false), formant()], &speech(), &policy).expect("routing");
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&report)).expect("report json");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        assert_eq!(<RouteReport as data_model::FromData>::from_data(&value).expect("report back"), report);
    }
}
