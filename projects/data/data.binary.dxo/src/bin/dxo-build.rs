//! `dxo-build` — generic `.dxo` asset builder (design contract 43).
//!
//! Usage: `dxo-build <build.json> [output-dir]`
//!
//! Reads a `dxo.build.v1` JSON spec, loads each tensor as a byte range of a
//! staged blob file next to the spec, builds the asset deterministically,
//! publishes it into `output-dir` (default: the spec's directory), then
//! re-opens and runs full acceptance before printing the semantic digest.
//!
//! Format knowledge (IDX, tar, parquet, safetensors) stays in the caller
//! (the TS prepare scripts); this binary only knows the container.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::ExitCode,
};

use data_text_json::ast::{JsonObject, JsonValueNode};

use data_binary_dxo::{
    Asset, AssetSpec, DatasetDesc, Dtype, FieldDesc, Kind, Provenance, SplitDesc, TensorInput, WeightsDesc, build, sample_boundaries,
};

const SCHEMA: &str = "dxo.build.v1";

#[derive(Debug)]
struct BuildSpec {
    schema: String,
    kind: KindSpec,
    output: String,
    tensors: Vec<TensorSpec>,
    dataset: Option<DatasetSpec>,
    weights: Option<WeightsSpec>,
    provenance: Option<ProvenanceSpec>,
}

#[derive(Debug)]
enum KindSpec {
    Dataset,
    Weights,
}

#[derive(Debug)]
struct TensorSpec {
    key: String,
    dtype: String,
    shape: Vec<u64>,
    file: String,
    offset: u64,
    length: u64,
    /// Explicit absolute logical split points; mutually exclusive with `samples_per_chunk`.
    boundaries: Option<Vec<u64>>,
    samples_per_chunk: Option<u64>,
}

#[derive(Debug)]
struct DatasetSpec {
    splits: Vec<SplitSpec>,
}

#[derive(Debug)]
struct SplitSpec {
    name: String,
    sample_count: u64,
    fields: Vec<FieldSpec>,
}

#[derive(Debug)]
struct FieldSpec {
    name: String,
    tensor_key: String,
    role: String,
}

#[derive(Debug)]
struct WeightsSpec {
    architecture_id: String,
    state_dict_contract: String,
    entries: Vec<WeightEntrySpec>,
}

#[derive(Debug)]
struct WeightEntrySpec {
    tensor_key: String,
    role: String,
}

#[derive(Debug)]
struct ProvenanceSpec {
    upstream_uri: Option<String>,
    revision: Option<String>,
    input_sha256: Vec<String>,
    license: Option<String>,
    tool_version: Option<String>,
}

fn parse_object<'a>(node: &'a JsonValueNode, context: &str) -> Result<&'a JsonObject, String> {
    node.as_object().ok_or_else(|| format!("{context} must be an object"))
}

fn check_keys(object: &JsonObject, allowed: &[&str], context: &str) -> Result<(), String> {
    for field in &object.fields {
        if !allowed.contains(&field.name.value.as_str()) {
            return Err(format!("{context}: unknown field `{}`", field.name.value));
        }
    }
    Ok(())
}

fn required<'a>(object: &'a JsonObject, key: &str, context: &str) -> Result<&'a JsonValueNode, String> {
    object.get(key).ok_or_else(|| format!("{context}: missing field `{key}`"))
}

fn parse_string(value: &JsonValueNode, context: &str) -> Result<String, String> {
    value.as_str().map(str::to_string).ok_or_else(|| format!("{context} must be a string"))
}

fn parse_u64(value: &JsonValueNode, context: &str) -> Result<u64, String> {
    value.as_i128().and_then(|number| u64::try_from(number).ok()).ok_or_else(|| format!("{context} must be an unsigned integer"))
}

fn parse_string_list(value: &JsonValueNode, context: &str) -> Result<Vec<String>, String> {
    let items = value.as_array().ok_or_else(|| format!("{context} must be an array"))?;
    items.elements.iter().map(|item| parse_string(item, context)).collect()
}

fn parse_u64_list(value: &JsonValueNode, context: &str) -> Result<Vec<u64>, String> {
    let items = value.as_array().ok_or_else(|| format!("{context} must be an array"))?;
    items.elements.iter().map(|item| parse_u64(item, context)).collect()
}

fn optional_string(object: &JsonObject, key: &str, context: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_string(value, &format!("{context}.{key}"))?)),
    }
}

fn parse_build_spec(text: &str) -> Result<BuildSpec, String> {
    let root = data_text_json::parse(text)?;
    let object = parse_object(&root, "build spec")?;
    check_keys(object, &["schema", "kind", "output", "tensors", "dataset", "weights", "provenance"], "build spec")?;
    let kind = match parse_string(required(object, "kind", "build spec")?, "build spec.kind")?.as_str() {
        "dataset" => KindSpec::Dataset,
        "weights" => KindSpec::Weights,
        other => return Err(format!("build spec: unknown kind `{other}`")),
    };
    let mut tensors = Vec::new();
    for (index, item) in required(object, "tensors", "build spec")?
        .as_array()
        .ok_or("build spec.tensors must be an array")?
        .elements
        .iter()
        .enumerate()
    {
        let context = format!("build spec.tensors[{index}]");
        let tensor = parse_object(item, &context)?;
        check_keys(tensor, &["key", "dtype", "shape", "file", "offset", "length", "boundaries", "samples_per_chunk"], &context)?;
        tensors.push(TensorSpec {
            key: parse_string(required(tensor, "key", &context)?, &context)?,
            dtype: parse_string(required(tensor, "dtype", &context)?, &context)?,
            shape: parse_u64_list(required(tensor, "shape", &context)?, &context)?,
            file: parse_string(required(tensor, "file", &context)?, &context)?,
            offset: match tensor.get("offset") {
                None | Some(JsonValueNode::Null(_)) => 0,
                Some(value) => parse_u64(value, &format!("{context}.offset"))?,
            },
            length: parse_u64(required(tensor, "length", &context)?, &context)?,
            boundaries: match tensor.get("boundaries") {
                None | Some(JsonValueNode::Null(_)) => None,
                Some(value) => Some(parse_u64_list(value, &format!("{context}.boundaries"))?),
            },
            samples_per_chunk: match tensor.get("samples_per_chunk") {
                None | Some(JsonValueNode::Null(_)) => None,
                Some(value) => Some(parse_u64(value, &format!("{context}.samples_per_chunk"))?),
            },
        });
    }
    let dataset = match object.get("dataset") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => {
            let context = "build spec.dataset";
            let dataset = parse_object(value, context)?;
            check_keys(dataset, &["splits"], context)?;
            let mut splits = Vec::new();
            for (index, item) in required(dataset, "splits", context)?
                .as_array()
                .ok_or("build spec.dataset.splits must be an array")?
                .elements
                .iter()
                .enumerate()
            {
                let split_context = format!("{context}.splits[{index}]");
                let split = parse_object(item, &split_context)?;
                check_keys(split, &["name", "sample_count", "fields"], &split_context)?;
                let mut fields = Vec::new();
                for (field_index, field_item) in required(split, "fields", &split_context)?
                    .as_array()
                    .ok_or("build spec.dataset.splits[].fields must be an array")?
                    .elements
                    .iter()
                    .enumerate()
                {
                    let field_context = format!("{split_context}.fields[{field_index}]");
                    let field = parse_object(field_item, &field_context)?;
                    check_keys(field, &["name", "tensor_key", "role"], &field_context)?;
                    fields.push(FieldSpec {
                        name: parse_string(required(field, "name", &field_context)?, &field_context)?,
                        tensor_key: parse_string(required(field, "tensor_key", &field_context)?, &field_context)?,
                        role: parse_string(required(field, "role", &field_context)?, &field_context)?,
                    });
                }
                splits.push(SplitSpec {
                    name: parse_string(required(split, "name", &split_context)?, &split_context)?,
                    sample_count: parse_u64(required(split, "sample_count", &split_context)?, &split_context)?,
                    fields,
                });
            }
            Some(DatasetSpec { splits })
        }
    };
    let weights = match object.get("weights") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => {
            let context = "build spec.weights";
            let weights = parse_object(value, context)?;
            check_keys(weights, &["architecture_id", "state_dict_contract", "entries"], context)?;
            let mut entries = Vec::new();
            for (index, item) in required(weights, "entries", context)?
                .as_array()
                .ok_or("build spec.weights.entries must be an array")?
                .elements
                .iter()
                .enumerate()
            {
                let entry_context = format!("{context}.entries[{index}]");
                let entry = parse_object(item, &entry_context)?;
                check_keys(entry, &["tensor_key", "role"], &entry_context)?;
                entries.push(WeightEntrySpec {
                    tensor_key: parse_string(required(entry, "tensor_key", &entry_context)?, &entry_context)?,
                    role: parse_string(required(entry, "role", &entry_context)?, &entry_context)?,
                });
            }
            Some(WeightsSpec {
                architecture_id: parse_string(required(weights, "architecture_id", context)?, context)?,
                state_dict_contract: parse_string(required(weights, "state_dict_contract", context)?, context)?,
                entries,
            })
        }
    };
    let provenance = match object.get("provenance") {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => {
            let context = "build spec.provenance";
            let provenance = parse_object(value, context)?;
            check_keys(provenance, &["upstream_uri", "revision", "input_sha256", "license", "tool_version"], context)?;
            Some(ProvenanceSpec {
                upstream_uri: optional_string(provenance, "upstream_uri", context)?,
                revision: optional_string(provenance, "revision", context)?,
                input_sha256: match provenance.get("input_sha256") {
                    None | Some(JsonValueNode::Null(_)) => Vec::new(),
                    Some(value) => parse_string_list(value, &format!("{context}.input_sha256"))?,
                },
                license: optional_string(provenance, "license", context)?,
                tool_version: optional_string(provenance, "tool_version", context)?,
            })
        }
    };
    Ok(BuildSpec {
        schema: parse_string(required(object, "schema", "build spec")?, "build spec.schema")?,
        kind,
        output: parse_string(required(object, "output", "build spec")?, "build spec.output")?,
        tensors,
        dataset,
        weights,
        provenance,
    })
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("dxo-build: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut positional: Vec<String> = Vec::new();
    let mut volume_width: u64 = 0;
    let mut max_volume_bytes: Option<u64> = None;
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        match flag {
            "--volume-width" => {
                let value = inline.or_else(|| it.next().cloned()).ok_or("--volume-width requires a value")?;
                volume_width = value.parse().map_err(|_| format!("invalid --volume-width {value:?}"))?;
            }
            "--max-volume-bytes" => {
                let value = inline.or_else(|| it.next().cloned()).ok_or("--max-volume-bytes requires a value")?;
                max_volume_bytes = Some(value.parse().map_err(|_| format!("invalid --max-volume-bytes {value:?}"))?);
            }
            _ => positional.push(arg.clone()),
        }
    }
    if positional.is_empty() || positional.len() > 2 {
        return Err(
            "usage: dxo-build <build.json> [output-dir] [--volume-width N --max-volume-bytes N]".to_string()
        );
    }
    let spec_path = PathBuf::from(&positional[0]);
    let base_dir = spec_path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let output_dir = positional.get(1).map(PathBuf::from).unwrap_or_else(|| base_dir.clone());

    let raw = std::fs::read(&spec_path).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    let text = std::str::from_utf8(&raw).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    let spec = parse_build_spec(text).map_err(|e| format!("{}: {e}", spec_path.display()))?;
    if spec.schema != SCHEMA {
        return Err(format!("unsupported schema {:?}, expected {SCHEMA:?}", spec.schema));
    }

    let mut tensors: Vec<TensorInput> = Vec::new();
    let mut boundaries: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for t in &spec.tensors {
        let dtype = match t.dtype.as_str() {
            "u8" => Dtype::U8,
            "f32" => Dtype::F32,
            other => return Err(format!("tensor {}: unsupported dtype {other:?}", t.key)),
        };
        let elem = if dtype == Dtype::U8 { 1u64 } else { 4 };
        let product: u64 = t.shape.iter().product();
        if product.checked_mul(elem) != Some(t.length) {
            return Err(format!("tensor {}: shape {:?} x {elem} bytes != length {}", t.key, t.shape, t.length));
        }
        let data = read_range(&base_dir.join(&t.file), t.offset, t.length)?;
        if let Some(list) = &t.boundaries {
            if t.samples_per_chunk.is_some() {
                return Err(format!("tensor {}: boundaries and samples_per_chunk are mutually exclusive", t.key));
            }
            boundaries.insert(t.key.clone(), list.clone());
        }
        else if let Some(spc) = t.samples_per_chunk {
            let sample_count = *t.shape.first().ok_or_else(|| format!("tensor {}: empty shape", t.key))?;
            if sample_count == 0 || t.length % sample_count != 0 {
                return Err(format!("tensor {}: length not divisible by sample count", t.key));
            }
            let bytes_per_sample = t.length / sample_count;
            boundaries.insert(t.key.clone(), sample_boundaries(sample_count, bytes_per_sample, spc));
        }
        tensors.push(TensorInput { key: t.key.clone(), dtype, shape: t.shape.clone(), data });
    }

    let kind = match spec.kind {
        KindSpec::Dataset => Kind::Dataset,
        KindSpec::Weights => Kind::Weights,
    };
    let dataset = spec.dataset.map(|d| DatasetDesc {
        splits: d
            .splits
            .into_iter()
            .map(|s| SplitDesc {
                name: s.name,
                sample_count: s.sample_count,
                fields: s.fields.into_iter().map(|f| FieldDesc { name: f.name, tensor_key: f.tensor_key, role: f.role }).collect(),
            })
            .collect(),
    });
    let weights = spec.weights.map(|w| WeightsDesc {
        architecture_id: w.architecture_id,
        state_dict_contract: w.state_dict_contract,
        entries: w.entries.into_iter().map(|e| data_binary_dxo::WeightEntry { tensor_key: e.tensor_key, role: e.role }).collect(),
    });
    let provenance = spec.provenance.map(|p| Provenance {
        upstream_uri: p.upstream_uri,
        revision: p.revision,
        input_sha256: p.input_sha256,
        license: p.license,
        tool_version: p.tool_version,
    });

    let asset_spec = AssetSpec { kind, tensors, boundaries, dataset, weights, provenance, volume_width, max_volume_bytes };

    let artifact = build(&asset_spec).map_err(|e| format!("build: {e}"))?;
    artifact.publish(&output_dir, &spec.output).map_err(|e| format!("publish: {e}"))?;

    let main_path = output_dir.join(&spec.output);
    let mut asset = Asset::open(&main_path).map_err(|e| format!("open: {e}"))?;
    asset.verify_all().map_err(|e| format!("verify_all: {e}"))?;

    let digest: String = asset.index().semantic_sha256.iter().map(|b| format!("{b:02x}")).collect();
    println!("published {}", main_path.display());
    println!("semantic_sha256 {digest}");
    Ok(())
}

fn read_range(path: &Path, offset: u64, length: u64) -> Result<Vec<u8>, String> {
    let mut fh = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    fh.seek(SeekFrom::Start(offset)).map_err(|e| format!("{}: seek: {e}", path.display()))?;
    let mut buf = vec![0u8; length as usize];
    fh.read_exact(&mut buf).map_err(|e| format!("{}: read: {e}", path.display()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"{
        "schema": "dxo.build.v1",
        "kind": "dataset",
        "output": "out.dxo",
        "tensors": [{
            "key": "tokens",
            "dtype": "u8",
            "shape": [4, 4],
            "file": "tokens.bin",
            "length": 16,
            "samples_per_chunk": 2
        }],
        "provenance": {"input_sha256": ["abc"]}
    }"#;

    #[test]
    fn build_spec_defaults_and_optional_sections_parse() {
        let spec = parse_build_spec(MINIMAL).expect("spec");
        assert_eq!(spec.schema, SCHEMA);
        assert!(matches!(spec.kind, KindSpec::Dataset));
        assert_eq!(spec.tensors[0].offset, 0);
        assert_eq!(spec.tensors[0].samples_per_chunk, Some(2));
        assert!(spec.tensors[0].boundaries.is_none());
        assert!(spec.dataset.is_none() && spec.weights.is_none());
        let provenance = spec.provenance.expect("provenance");
        assert_eq!(provenance.input_sha256, vec!["abc".to_string()]);
        assert!(provenance.upstream_uri.is_none());
    }

    #[test]
    fn build_spec_rejects_unknown_fields_and_wrong_types() {
        let unknown = MINIMAL.replace("\"output\"", "\"extra\": 1, \"output\"");
        let error = parse_build_spec(&unknown).expect_err("unknown field");
        assert!(error.contains("unknown field `extra`"), "{error}");

        let wrong_type = MINIMAL.replace("\"length\": 16", "\"length\": \"16\"");
        assert!(parse_build_spec(&wrong_type).is_err(), "string length is rejected");
    }
}
