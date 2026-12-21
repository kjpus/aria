use serde::{Deserialize, Serialize};

use crate::settings::AiAnalysisDepth;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEntityKind {
    Composition,
    Composer,
    Conductor,
    Ensemble,
    Soloist,
    Artist,
}

impl ContextEntityKind {
    pub fn as_cache_prefix(self) -> &'static str {
        match self {
            Self::Composition => "composition",
            Self::Composer => "composer",
            Self::Conductor => "conductor",
            Self::Ensemble => "ensemble",
            Self::Soloist => "soloist",
            Self::Artist => "artist",
        }
    }

    pub fn is_composition(self) -> bool {
        matches!(self, Self::Composition)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSourceMode {
    #[default]
    Auto,
    Wiki,
    Ai,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextLookupRequest {
    pub kind: ContextEntityKind,
    pub title: String,
    #[serde(default)]
    pub composer: Option<String>,
    #[serde(default)]
    pub catalog: Option<String>,
    #[serde(default)]
    pub movement: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub musicbrainz_id: Option<String>,
    #[serde(default)]
    pub force_refresh: bool,
    #[serde(default)]
    pub source_mode: ContextSourceMode,
    #[serde(default)]
    pub cache_only: bool,
    #[serde(default)]
    pub ai_depth: Option<AiAnalysisDepth>,
    #[serde(default)]
    pub ai_custom_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextFact {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextExternalLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextArticleSection {
    pub title: String,
    pub level: u8,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub subsections: Vec<ContextArticleSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextNotesResponse {
    pub cache_key: String,
    pub kind: ContextEntityKind,
    pub found: bool,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub sections: Vec<ContextArticleSection>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub facts: Vec<ContextFact>,
    pub source_label: String,
    #[serde(default)]
    pub links: Vec<ContextExternalLink>,
    pub fetched_at: String,
    #[serde(default)]
    pub from_cache: bool,
    #[serde(default)]
    pub is_ai_generated: bool,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub cache_version: u8,
}
