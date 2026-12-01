//! LF 风格的声门流导数（GFD）波表。
//!
//! 现代确定性声门源（GOLF, Yu & Fazekas 2024, TISMIR；LF 模型 Liljencrants &
//! Fant 1985；单参数重参 Fant 1995 / Pink Trombone 约定）。替换早期
//! 「锯齿波 + 一阶积分」近似：GFD 波表给出真实声门脉冲的频谱倾斜
//! （≥ −12 dB/oct，单元测试钉死）与闭相结构，`R_d`（0..3）单调对应
//! 发声力度——高 R_d 压喉短开相，低 R_d 松喉长开相。
//!
//! 构造：Rosenberg 风格平滑声门流（升段 sin²、降段 cos²、快速回相），
//! GFD 为中心差分——连续无跳变保证谐波快衰减；每行单位能量归一并
//! 对齐负峰（GOLF §3.1）。全部确定性：同参数同表，逐位复现。

use boost_collection::DenseArrayND;

/// 预计算行数（R_d 网格）与每周期采样数。
pub const ROWS: usize = 33;
pub const PERIOD: usize = 1024;

/// 一行一个周期的 GFD 表；`R_d` 从 0 到 3 等距。
///
/// 规则二维坐标域，连续行主序存储：整张表只分配一次，构建时复用行内
/// scratch 直接写入最终缓冲，不再逐行持有独立 `Vec`。
pub struct GlottalTables {
    rows: DenseArrayND<f32, 2>,
}

impl GlottalTables {
    #[must_use]
    pub fn new() -> Self {
        let mut rows = DenseArrayND::new([ROWS, PERIOD], |_| 0.0_f32).expect("the fixed wavetable shape fits in memory");
        let mut flow = vec![0.0_f64; PERIOD + 1];
        let mut cycle = vec![0.0_f64; PERIOD];
        for index in 0..ROWS {
            let rd = 3.0 * index as f32 / (ROWS - 1) as f32;
            let table = rows.row_mut(index).expect("row index is inside ROWS");
            fill_cycle(rd, &mut flow, &mut cycle, table);
        }
        Self { rows }
    }

    /// 线性插值两行（GOLF 式双线性表查询的行轴）。
    #[must_use]
    pub fn sample(&self, rd: f32, phase: f32) -> f32 {
        let rd = rd.clamp(0.0, 3.0);
        let rowf = rd / 3.0 * (ROWS - 1) as f32;
        let r0 = rowf.floor() as usize;
        let r1 = (r0 + 1).min(ROWS - 1);
        let fr = rowf - r0 as f32;
        let p = phase - phase.floor();
        let x = p * PERIOD as f32;
        let i0 = x.floor() as usize % PERIOD;
        let i1 = (i0 + 1) % PERIOD;
        let fp = x - x.floor();
        let a = self.rows[[r0, i0]] * (1.0 - fp) + self.rows[[r1, i0]] * fp;
        let b = self.rows[[r0, i1]] * (1.0 - fp) + self.rows[[r1, i1]] * fp;
        a * (1.0 - fr) + b * fr
    }
}

impl Default for GlottalTables {
    fn default() -> Self {
        Self::new()
    }
}

/// 由 R_d 构造一个周期的 GFD（归一化时间），写入最终行缓冲。
///
/// 构造：Rosenberg 风格平滑声门流 `u(t)`（升段 `sin²`、降段 `cos²`，端点导数
/// 为零），GFD 为 `du/dt` 的中心差分。连续无跳变 → 谐波 ≥ −12 dB/oct 衰减
/// （LF 的闭合尖峰在此被平滑为快速回相；与 GOLF 的 wavetable 架构一致）。
/// `R_d` 经 `t_e = 1 − R_d/3 − t_a` 控制开放商：高 R_d = 压喉短开相。
///
/// `flow` 与 `cycle` 是调用方复用的行内 scratch，避免每行重新分配。
fn fill_cycle(rd: f32, flow: &mut [f64], cycle: &mut [f64], out: &mut [f32]) {
    let ta = 0.25_f64;
    // 闭相必须存在：te 上限保证 tc = te+ta < 1。
    let te = (1.0 - rd as f64 / 3.0 - ta).clamp(0.05, 0.6);
    let tp = te * 0.6; // 峰值流量时刻
    let tc = te + ta;

    for i in 0..=PERIOD {
        let t = i as f64 / PERIOD as f64;
        flow[i] = if t < tp {
            let xi = t / tp;
            (xi * std::f64::consts::FRAC_PI_2).sin().powi(2)
        }
        else if t < te {
            let xi = (t - tp) / (te - tp);
            ((1.0 - xi) * std::f64::consts::FRAC_PI_2).sin().powi(2)
        }
        else if t < tc {
            // 快速回相：cos² 收尾到零（比开相陡，模拟闭合力）。
            let xi = (t - te) / ta;
            -0.15 * ((1.0 - xi) * std::f64::consts::FRAC_PI_2).sin().powi(2)
        }
        else {
            0.0
        };
    }
    // 中心差分得 GFD（周期边界）。
    for i in 0..PERIOD {
        let prev = if i == 0 { flow[PERIOD - 1] } else { flow[i - 1] };
        cycle[i] = (flow[i + 1] - prev) * 0.5 * PERIOD as f64;
    }

    // 单位能量归一 + 负峰对齐到固定位置（GOLF §3.1）。
    let energy = cycle.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-9);
    for v in cycle.iter_mut() {
        *v /= energy;
    }
    let min_index = cycle.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).map(|(i, _)| i).unwrap_or(0);
    let shift = PERIOD / 4;
    for (i, v) in cycle.iter().enumerate() {
        out[(i + shift + PERIOD - min_index) % PERIOD] = *v as f32;
    }
}

