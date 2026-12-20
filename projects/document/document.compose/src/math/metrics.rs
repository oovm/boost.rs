use data_model::{DataError, DataValue, FromData, ToData};

use super::formula::{Fixed, GlyphKey};

#[derive(Debug, Clone, Copy, data_model::ToData, data_model::FromData, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MathConstant {
    ScriptPercentScaleDown,
    ScriptScriptPercentScaleDown,
    DelimitedSubFormulaMinHeight,
    DisplayOperatorMinHeight,
    MathLeading,
    AxisHeight,
    AccentBaseHeight,
    FlattenedAccentBaseHeight,
    SubscriptShiftDown,
    SubscriptTopMax,
    SubscriptBaselineDropMin,
    SuperscriptShiftUp,
    SuperscriptShiftUpCramped,
    SuperscriptBottomMin,
    SuperscriptBaselineDropMax,
    SubSuperscriptGapMin,
    SuperscriptBottomMaxWithSubscript,
    SpaceAfterScript,
    UpperLimitGapMin,
    UpperLimitBaselineRiseMin,
    LowerLimitGapMin,
    LowerLimitBaselineDropMin,
    StackTopShiftUp,
    StackTopDisplayStyleShiftUp,
    StackBottomShiftDown,
    StackBottomDisplayStyleShiftDown,
    StackGapMin,
    StackDisplayStyleGapMin,
    StretchStackTopShiftUp,
    StretchStackBottomShiftDown,
    StretchStackGapAboveMin,
    StretchStackGapBelowMin,
    FractionNumeratorShiftUp,
    FractionNumeratorDisplayStyleShiftUp,
    FractionDenominatorShiftDown,
    FractionDenominatorDisplayStyleShiftDown,
    FractionNumeratorGapMin,
    FractionNumDisplayStyleGapMin,
    FractionRuleThickness,
    FractionDenominatorGapMin,
    FractionDenomDisplayStyleGapMin,
    SkewedFractionHorizontalGap,
    SkewedFractionVerticalGap,
    OverbarVerticalGap,
    OverbarRuleThickness,
    OverbarExtraAscender,
    UnderbarVerticalGap,
    UnderbarRuleThickness,
    UnderbarExtraDescender,
    RadicalVerticalGap,
    RadicalDisplayStyleVerticalGap,
    RadicalRuleThickness,
    RadicalExtraAscender,
    RadicalKernBeforeDegree,
    RadicalKernAfterDegree,
    RadicalDegreeBottomRaisePercent,
}

impl data_model::DataKey for MathConstant {
    fn encode_key(&self) -> String {
        match self.to_data() {
            DataValue::String(name) => name,
            _ => String::new(),
        }
    }

    fn decode_key(key: &str) -> Result<Self, DataError> {
        Self::from_data(&DataValue::String(key.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, data_model::ToData, data_model::FromData, PartialEq)]
pub struct GlyphMetrics {
    pub width: Fixed,
    pub height: Fixed,
    pub depth: Fixed,
    pub italic_correction: Fixed,
    /// MathTopAccentAttachment TopRight Y value in em units
    pub top_accent_attachment: Fixed,
}

#[derive(Debug, Clone, data_model::ToData, data_model::FromData, PartialEq)]
pub struct DelimiterVariant {
    pub glyph: GlyphKey,
}

#[derive(Debug, Clone, data_model::ToData, data_model::FromData, PartialEq)]
pub struct DelimiterComponent {
    pub glyph: GlyphKey,
    pub is_extender: bool,
    pub start_connector: Fixed,
    pub end_connector: Fixed,
    pub full_advance: Fixed,
}

#[derive(Debug, Clone, data_model::ToData, data_model::FromData, PartialEq)]
pub struct DelimiterConstruction {
    pub variants: Vec<DelimiterVariant>,
    pub components: Vec<DelimiterComponent>,
}

#[derive(Debug, Clone, data_model::ToData, data_model::FromData, PartialEq)]
pub struct FontMetricsData {
    pub family: String,
    pub units_per_em: u16,
    pub constants: std::collections::HashMap<MathConstant, Fixed>,
    pub glyphs: std::collections::HashMap<GlyphKey, GlyphMetrics>,
    pub glyph_paths: std::collections::HashMap<GlyphKey, String>,
    pub delimiters: std::collections::HashMap<GlyphKey, DelimiterConstruction>,
    /// OpenType `ssty` script-style alternates, in level order: the first entry
    /// is the script design and the second the script-script design. Keyed by
    /// the base glyph key, empty when the font publishes no such feature.
    #[serde(default)]
    pub script_variants: std::collections::HashMap<GlyphKey, Vec<GlyphKey>>,
}

impl FontMetricsData {
    pub fn new(family: String, units_per_em: u16) -> Self {
        Self {
            family,
            units_per_em,
            constants: std::collections::HashMap::new(),
            glyphs: std::collections::HashMap::new(),
            glyph_paths: std::collections::HashMap::new(),
            delimiters: std::collections::HashMap::new(),
            script_variants: std::collections::HashMap::new(),
        }
    }
}
