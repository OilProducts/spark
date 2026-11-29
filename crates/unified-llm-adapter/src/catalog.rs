use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

static CATALOG: OnceLock<ModelCatalog> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    pub display_name: String,
    pub context_window: Option<i64>,
    pub supports_tools: bool,
    pub supports_vision: bool,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub supported_thinking: Vec<String>,
    #[serde(default)]
    pub supported_reasoning_modes: Vec<String>,
    #[serde(default)]
    pub supported_reasoning_summaries: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_million: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_million: Option<f64>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCatalog {
    models: Vec<ModelInfo>,
    #[serde(default)]
    pub provider_reasoning_efforts: std::collections::BTreeMap<String, Vec<String>>,
    /// Provider -> callable model ID -> capability notes. Discovery applies these
    /// to live provider-listed IDs only; they never add catalog models.
    #[serde(default)]
    pub discovery_notes:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, DiscoveryNote>>,
}

/// Each present field replaces the discovered model's value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryNote {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_thinking: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_reasoning_modes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_reasoning_summaries: Option<Vec<String>>,
}

impl ModelCatalog {
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum CatalogInput {
            Catalog(ModelCatalog),
            Models(Vec<ModelInfo>),
        }
        Ok(match serde_json::from_str(text)? {
            CatalogInput::Catalog(catalog) => catalog,
            CatalogInput::Models(models) => Self {
                models,
                provider_reasoning_efforts: Default::default(),
                discovery_notes: Default::default(),
            },
        })
    }

    pub fn development() -> &'static Self {
        CATALOG.get_or_init(|| {
            let resource = spark_assets::models::model_catalog_resource();
            let text = resource
                .text()
                .expect("development unified LLM model catalog must be UTF-8");
            Self::from_json(text).expect("development unified LLM model catalog must be valid")
        })
    }

    pub fn list_models(&self, provider: Option<&str>) -> Vec<ModelInfo> {
        let Some(provider) = provider else {
            return self.models.clone();
        };
        let provider = normalize(provider);
        self.models
            .iter()
            .filter(|model| normalize(&model.provider) == provider)
            .cloned()
            .collect()
    }

    pub fn get_model_info(&self, model_id: &str) -> Option<ModelInfo> {
        let model_id = normalize(model_id);
        self.models
            .iter()
            .find(|model| {
                normalize(&model.id) == model_id
                    || model
                        .aliases
                        .iter()
                        .any(|alias| normalize(alias) == model_id)
            })
            .cloned()
    }

    pub fn get_latest_model(&self, provider: &str, capability: Option<&str>) -> Option<ModelInfo> {
        if !is_native_default_provider(provider) {
            return None;
        }
        self.list_models(Some(provider))
            .into_iter()
            .find(|model| model_supports(model, capability))
    }
}

thread_local! {
    static THREAD_CATALOG: std::cell::RefCell<Option<ModelCatalog>> = const { std::cell::RefCell::new(None) };
}

/// Test seam: runs `f` with `catalog` standing in for the development
/// catalog on this thread only.
#[doc(hidden)]
pub fn with_thread_catalog<R>(catalog: ModelCatalog, f: impl FnOnce() -> R) -> R {
    let previous = THREAD_CATALOG.with(|cell| cell.replace(Some(catalog)));
    let result = f();
    THREAD_CATALOG.with(|cell| *cell.borrow_mut() = previous);
    result
}

fn with_catalog<R>(f: impl FnOnce(&ModelCatalog) -> R) -> R {
    THREAD_CATALOG.with(|cell| match cell.borrow().as_ref() {
        Some(catalog) => f(catalog),
        None => f(ModelCatalog::development()),
    })
}

pub fn get_model_info(model_id: &str) -> Option<ModelInfo> {
    with_catalog(|catalog| catalog.get_model_info(model_id))
}

pub fn list_models(provider: Option<&str>) -> Vec<ModelInfo> {
    with_catalog(|catalog| catalog.list_models(provider))
}

pub fn get_latest_model(provider: &str, capability: Option<&str>) -> Option<ModelInfo> {
    with_catalog(|catalog| catalog.get_latest_model(provider, capability))
}

fn model_supports(model: &ModelInfo, capability: Option<&str>) -> bool {
    let Some(capability) = capability else {
        return true;
    };
    match normalize(capability).trim_start_matches("supports_") {
        "tools" => model.supports_tools,
        "vision" => model.supports_vision,
        "reasoning" => !model.reasoning_efforts.is_empty(),
        "structured" | "structured_output" => model.supports_tools,
        _ => false,
    }
}

fn is_native_default_provider(provider: &str) -> bool {
    matches!(
        normalize(provider).as_str(),
        "openai" | "anthropic" | "gemini"
    )
}

fn normalize(value: &str) -> String {
    value.trim().to_lowercase()
}
