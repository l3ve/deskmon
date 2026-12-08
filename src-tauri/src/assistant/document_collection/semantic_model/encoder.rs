use super::{cache::Verified, Embedding, EmbeddingModel, EMBEDDING_DIM};
use objc2_foundation::{NSOperatingSystemVersion, NSProcessInfo};
use ort::{session::Session, value::Tensor};
use serde::Deserialize;
use std::{env, sync::Mutex};
use tokenizers::{Tokenizer, TruncationParams};

const MAX_BATCH_SIZE: usize = 16;

const MAX_TOKENS: usize = 512;
const QUERY_PREFIX: &str = "为这个句子生成表示以用于检索相关文章：";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimePackage<'a> {
    library: &'a str,
    #[cfg(debug_assertions)]
    cache_directory: &'a str,
}

pub(in super::super) struct Encoder {
    version: &'static str,
    tokenizer: Tokenizer,
    session: Mutex<Session>,
}

impl Encoder {
    pub(super) fn load(version: &'static str, artifacts: Verified) -> Result<Self, String> {
        Self::initialize_runtime()?;
        let mut tokenizer = Tokenizer::from_bytes(artifacts.tokenizer).map_err(encode_error)?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: MAX_TOKENS,
                ..Default::default()
            }))
            .map_err(encode_error)?;
        let session = Session::builder()
            .map_err(encode_error)?
            .with_intra_threads(2)
            .map_err(encode_error)?
            .with_intra_op_spinning(false)
            .map_err(encode_error)?
            .commit_from_memory(&artifacts.weights)
            .map_err(encode_error)?;
        let encoder = Self {
            version,
            tokenizer,
            session: Mutex::new(session),
        };
        // Validate the graph's input and output contract before publishing Ready.
        encoder.encode_query("本地语义检索")?;
        Ok(encoder)
    }

    pub(super) fn initialize_runtime() -> Result<(), String> {
        // The packaged runtime has minos 11.0 on both Mac architectures.
        let minimum = NSOperatingSystemVersion {
            majorVersion: 11,
            minorVersion: 0,
            patchVersion: 0,
        };
        if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(minimum) {
            return Err("本地语义模型需要 macOS 11 或更高版本".into());
        }
        let package: RuntimePackage<'_> =
            serde_json::from_str(include_str!("../../../../semantic-runtime.json"))
                .map_err(encode_error)?;
        let executable = env::current_exe().map_err(encode_error)?;
        let library = executable
            .parent()
            .filter(|folder| folder.ends_with("MacOS"))
            .and_then(|folder| folder.parent())
            .map(|contents| contents.join("Frameworks").join(package.library));
        #[cfg(debug_assertions)]
        let library = library.or_else(|| {
            let target = format!("{}-apple-darwin", env::consts::ARCH);
            Some(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(package.cache_directory)
                    .join(target)
                    .join(package.library),
            )
        });
        let library = library.ok_or("无法定位 Deskmon 的本地推理运行库")?;
        ort::init_from(library)
            .map_err(|error| format!("无法加载本地推理运行库：{error}"))?
            .with_telemetry(false)
            .commit();
        Ok(())
    }
}

impl EmbeddingModel for Encoder {
    fn version(&self) -> &str {
        self.version
    }

    fn encode_query(&self, query: &str) -> Result<Embedding, String> {
        let input = format!("{QUERY_PREFIX}{query}");
        self.encode_passages(&[&input])?
            .pop()
            .ok_or_else(|| encode_error("模型未输出查询向量"))
    }

    fn encode_passages(&self, passages: &[&str]) -> Result<Vec<Embedding>, String> {
        if passages.is_empty() {
            return Ok(Vec::new());
        }
        if passages.len() > MAX_BATCH_SIZE {
            return Err(encode_error("输入片段批次过大"));
        }
        let encoded = passages
            .iter()
            .map(|text| self.tokenizer.encode(*text, true))
            .collect::<Result<Vec<_>, _>>()
            .map_err(encode_error)?;
        let width = encoded.iter().map(|item| item.len()).max().unwrap_or(0);
        let shape = [encoded.len(), width];
        let mut input_ids = vec![0; encoded.len() * width];
        let mut attention_mask = vec![0; input_ids.len()];
        let mut token_type_ids = vec![0; input_ids.len()];
        for (row, item) in encoded.iter().enumerate() {
            let range = row * width..row * width + item.len();
            for (dest, &source) in input_ids[range.clone()].iter_mut().zip(item.get_ids()) {
                *dest = i64::from(source);
            }
            for (dest, &source) in attention_mask[range.clone()]
                .iter_mut()
                .zip(item.get_attention_mask())
            {
                *dest = i64::from(source);
            }
            for (dest, &source) in token_type_ids[range].iter_mut().zip(item.get_type_ids()) {
                *dest = i64::from(source);
            }
        }

        let mut session = self.session.lock().map_err(|_| super::UNAVAILABLE)?;
        let output = session.run(ort::inputs! {
            "input_ids" => Tensor::from_array((shape, input_ids)).map_err(encode_error)?,
            "attention_mask" => Tensor::from_array((shape, attention_mask)).map_err(encode_error)?,
            "token_type_ids" => Tensor::from_array((shape, token_type_ids)).map_err(encode_error)?,
        }).map_err(encode_error)?;
        let (dimensions, values) = output
            .get("last_hidden_state")
            .ok_or_else(|| encode_error("模型未输出末层状态"))?
            .try_extract_tensor::<f32>()
            .map_err(encode_error)?;
        if &**dimensions != [encoded.len() as i64, width as i64, EMBEDDING_DIM as i64] {
            return Err(encode_error("模型输出维度不兼容"));
        }
        values
            .chunks_exact(width * EMBEDDING_DIM)
            .map(|tokens| {
                // BGE pools the [CLS] token and normalizes it for cosine similarity.
                let cls = &tokens[..EMBEDDING_DIM];
                let norm = cls.iter().map(|value| value * value).sum::<f32>().sqrt();
                if !norm.is_finite() || norm == 0.0 {
                    return Err(encode_error("模型输出无效向量"));
                }
                Ok(std::array::from_fn(|index| cls[index] / norm))
            })
            .collect()
    }
}

fn encode_error(error: impl std::fmt::Display) -> String {
    format!("本地模型编码失败：{error}")
}
