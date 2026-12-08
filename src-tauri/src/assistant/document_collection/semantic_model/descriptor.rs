use super::{cache::Verified, EmbeddingModel, Encoder};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) struct Artifact {
    pub(super) name: &'static str,
    pub(super) remote_path: &'static str,
    pub(super) bytes: u64,
    pub(super) sha256: &'static str,
}

type LoadEncoder = fn(&'static Descriptor, Verified) -> Result<Arc<dyn EmbeddingModel>, String>;

pub(super) struct Descriptor {
    pub(super) name: &'static str,
    pub(super) revision: &'static str,
    // Keep this identity stable across app releases. Change it if artifacts
    // or any rule that affects the resulting vectors changes.
    pub(super) version: &'static str,
    pub(super) label: &'static str,
    pub(super) source: &'static str,
    pub(super) weights: Artifact,
    pub(super) tokenizer: Artifact,
    pub(super) load: LoadEncoder,
}

impl Descriptor {
    pub(super) fn total_bytes(&self) -> u64 {
        self.weights.bytes + self.tokenizer.bytes
    }

    pub(super) fn load(
        &'static self,
        artifacts: Verified,
    ) -> Result<Arc<dyn EmbeddingModel>, String> {
        let encoder = (self.load)(self, artifacts)?;
        if encoder.version() != self.version {
            return Err("本地模型的编码版本与模型描述不符".into());
        }
        Ok(encoder)
    }
}

// Oldest first. Keep supported older profiles here so compatible installations
// and indexes survive an application upgrade before the user starts a model update.
pub(super) static PROFILES: &[Descriptor] = &[Descriptor {
    name: "bge-small-zh-v1.5",
    revision: "75c43b069aac4d136ba6bc1122f995fedcfd2781",
    version: "bge-small-zh-v1.5/75c43b069aac4d136ba6bc1122f995fedcfd2781/cls-l2-v1",
    label: "BGE Small 中文 v1.5（量化）",
    source: "https://huggingface.co/Xenova/bge-small-zh-v1.5/resolve",
    weights: Artifact {
        name: "model_quantized.onnx",
        remote_path: "onnx/model_quantized.onnx",
        bytes: 24_010_842,
        sha256: "15b717c382bcb518ba457b93ea6850ede7f4f1cd8937454aa06972366cd19bcc",
    },
    tokenizer: Artifact {
        name: "tokenizer.json",
        remote_path: "tokenizer.json",
        bytes: 439_125,
        sha256: "48cea5d44424912a6fd1ea647bf4fe50b55ab8b1e5879c3275f80e339e8fae26",
    },
    load: |descriptor, artifacts| Ok(Arc::new(Encoder::load(descriptor.version, artifacts)?)),
}];
