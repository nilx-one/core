// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

//! World content: what a curated map object *is*, apart from what it means to
//! an Avaia and apart from a chance find.
//!
//! A [`Landmark`] is a map object with a reviewed public summary; a
//! [`Monument`] is a Landmark with a monument classification. An Artifact is
//! not a Landmark: [`ArtifactRef`] keeps the existing chance-find identity
//! (`art:seg:...`) and nothing here touches find, claim or pickup.
//!
//! These are contracts only: no store, endpoint, 3D loading or narration.
//! A catalog record is not a visit, consent, `BondChain` or Relationship, and
//! a count of landmarks is never an artifact count for proximity policy.
//!
//! Spec: 0x1 `documents/12-world-content-catalog.md`.

use core::fmt;

use serde::{Deserialize, Serialize};

use crate::GeoCoordinate;
use crate::find_item::artifact_segment;
use crate::scalar::DecimalU64;

/// Version of the world-content wire and of [`LandmarkKind`]'s vocabulary.
///
/// The kinds mirror Web's landmark mapping `1.0`; adding, removing or
/// renaming one raises this version.
pub const WORLD_CONTENT_VERSION: u32 = 1;

/// Longest catalog id, in bytes.
pub const CATALOG_ID_MAX: usize = 64;
/// Longest public name, in characters.
pub const LANDMARK_NAME_MAX: usize = 120;
/// Longest short description, in characters.
pub const LANDMARK_DESCRIPTION_MAX: usize = 500;
/// Longest same-origin model path, in bytes.
pub const MODEL_PATH_MAX: usize = 256;
/// Most source references on one summary.
pub const SOURCES_MAX: usize = 16;
/// Longest source reference, in bytes.
pub const SOURCE_REF_MAX: usize = 128;
/// Longest locale tag, in bytes.
pub const LOCALE_MAX: usize = 35;

/// Why a world-content value was refused. Every refusal is closed: there is
/// no partial record and no fallback kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldContentError {
    /// The catalog id is not `segment(.segment)+` of `[a-z0-9_]`.
    CatalogId,
    /// The kind is not in this version's vocabulary.
    UnknownKind,
    /// The monument kind is not `major` or `small`.
    UnknownMonumentKind,
    /// A Monument was built from a Landmark of a non-monument kind.
    NotAMonument,
    /// The name is empty, too long or carries control characters.
    Name,
    /// The description is empty, too long or carries control characters.
    Description,
    /// The locale is not a plain language tag.
    Locale,
    /// The model is not a same-origin `.glb` path with a SHA-256 digest.
    Model,
    /// A source reference is malformed, duplicated or there are too many.
    Source,
    /// The artifact id is not a canonical chance-find id.
    ArtifactId,
}

impl fmt::Display for WorldContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CatalogId => "invalid world catalog id",
            Self::UnknownKind => "unknown landmark kind",
            Self::UnknownMonumentKind => "unknown monument kind",
            Self::NotAMonument => "landmark kind is not a monument",
            Self::Name => "invalid landmark name",
            Self::Description => "invalid landmark description",
            Self::Locale => "invalid locale",
            Self::Model => "invalid model asset",
            Self::Source => "invalid source reference",
            Self::ArtifactId => "invalid artifact id",
        })
    }
}

impl std::error::Error for WorldContentError {}

macro_rules! closed_enum {
    ($(#[$meta:meta])* $name:ident, $error:expr, { $($(#[$vmeta:meta])* $variant:ident => $code:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// Every value of this version, in table order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Wire code.
            #[must_use]
            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code),+
                }
            }

            /// Parses a wire code; an unknown code is refused, never mapped.
            ///
            /// # Errors
            ///
            /// Returns the matching [`WorldContentError`] for an unknown code.
            pub fn from_code(code: &str) -> Result<Self, WorldContentError> {
                Self::ALL
                    .iter()
                    .copied()
                    .find(|value| value.code() == code)
                    .ok_or($error)
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.code())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let code = String::deserialize(deserializer)?;
                Self::from_code(&code).map_err(serde::de::Error::custom)
            }
        }
    };
}

closed_enum!(
    /// Normalized landmark kind, version [`WORLD_CONTENT_VERSION`].
    LandmarkKind, WorldContentError::UnknownKind, {
        /// A park of at least the mapping's minimum area.
        Park => "park",
        /// A lake.
        Lake => "lake",
        /// A nature reserve.
        NatureReserve => "nature_reserve",
        /// A viewpoint.
        Viewpoint => "viewpoint",
        /// A beach.
        Beach => "beach",
        /// A peak.
        Peak => "peak",
        /// A castle.
        Castle => "castle",
        /// A fort.
        Fort => "fort",
        /// An archaeological site.
        ArchaeologicalSite => "archaeological_site",
        /// Ruins.
        Ruins => "ruins",
        /// A historic building.
        HistoricBuilding => "historic_building",
        /// A museum.
        Museum => "museum",
        /// A monument with a large footprint.
        MajorMonument => "major_monument",
        /// An artwork.
        Artwork => "artwork",
        /// A fountain.
        Fountain => "fountain",
        /// A bridge.
        Bridge => "bridge",
        /// A tower.
        Tower => "tower",
        /// A church.
        Church => "church",
        /// A monument with a small footprint.
        SmallMonument => "small_monument",
        /// A shrine.
        Shrine => "shrine",
        /// A cross.
        Cross => "cross",
        /// A spring.
        Spring => "spring",
        /// A bench.
        Bench => "bench",
        /// A picnic site.
        PicnicSite => "picnic_site",
        /// An information point.
        Information => "information",
        /// A bird hide.
        BirdHide => "bird_hide",
        /// A cairn.
        Cairn => "cairn",
        /// A camp site.
        CampSite => "camp_site",
    }
);

closed_enum!(
    /// The finite monument classification; a grouping of the monument
    /// landmark kinds, not a second identity.
    MonumentKind, WorldContentError::UnknownMonumentKind, {
        /// [`LandmarkKind::MajorMonument`].
        Major => "major",
        /// [`LandmarkKind::SmallMonument`].
        Small => "small",
    }
);

impl LandmarkKind {
    /// The monument classification of a monument kind, else `None`.
    #[must_use]
    pub const fn monument_kind(self) -> Option<MonumentKind> {
        match self {
            Self::MajorMonument => Some(MonumentKind::Major),
            Self::SmallMonument => Some(MonumentKind::Small),
            _ => None,
        }
    }
}

impl MonumentKind {
    /// The landmark kind this classification stands for.
    #[must_use]
    pub const fn landmark_kind(self) -> LandmarkKind {
        match self {
            Self::Major => LandmarkKind::MajorMonument,
            Self::Small => LandmarkKind::SmallMonument,
        }
    }
}

/// Stable catalog identifier such as `kyiv.motherland`.
///
/// Dot-separated lowercase segments, at least two. It can never equal a raw
/// archive id or a chance-find id: those carry `/`, `:` or no dot.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CatalogId(String);

impl CatalogId {
    /// Validates a catalog id.
    ///
    /// # Errors
    ///
    /// Returns [`WorldContentError::CatalogId`] for any other shape.
    pub fn new(id: &str) -> Result<Self, WorldContentError> {
        let valid = id.len() <= CATALOG_ID_MAX
            && id.split('.').count() >= 2
            && id.split('.').all(|segment| {
                segment
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_lowercase())
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            });
        if valid {
            Ok(Self(id.to_owned()))
        } else {
            Err(WorldContentError::CatalogId)
        }
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CatalogId {
    type Error = WorldContentError;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(&id)
    }
}

impl From<CatalogId> for String {
    fn from(id: CatalogId) -> Self {
        id.0
    }
}

/// A versioned, same-origin `.glb` model with its content digest.
///
/// The bytes live in an asset store; the record only names them. A missing
/// model is `None` on the summary, never an invented default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "ModelAssetWire")]
pub struct ModelAsset {
    path: String,
    sha256: String,
    revision: DecimalU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelAssetWire {
    path: String,
    sha256: String,
    revision: DecimalU64,
}

impl ModelAsset {
    /// Validates a model descriptor: an absolute same-origin path ending in
    /// `.glb` without traversal, query or scheme, and a lowercase hex SHA-256.
    ///
    /// # Errors
    ///
    /// Returns [`WorldContentError::Model`] otherwise.
    pub fn new(path: &str, sha256: &str, revision: u64) -> Result<Self, WorldContentError> {
        let path_ok = path.len() <= MODEL_PATH_MAX
            && path.starts_with('/')
            && !path.starts_with("//")
            // Exactly `.glb`: one canonical form, no case variants.
            && path.strip_suffix(".glb").is_some()
            && path.split('/').skip(1).all(|segment| {
                !segment.is_empty()
                    && segment != "."
                    && segment != ".."
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            });
        let digest_ok = sha256.len() == 64
            && sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if path_ok && digest_ok {
            Ok(Self {
                path: path.to_owned(),
                sha256: sha256.to_owned(),
                revision: DecimalU64::new(revision),
            })
        } else {
            Err(WorldContentError::Model)
        }
    }

    /// Same-origin path of the `.glb`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Lowercase hex SHA-256 of the asset bytes.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Asset revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision.get()
    }
}

impl TryFrom<ModelAssetWire> for ModelAsset {
    type Error = WorldContentError;
    fn try_from(wire: ModelAssetWire) -> Result<Self, Self::Error> {
        Self::new(&wire.path, &wire.sha256, wire.revision.get())
    }
}

/// What every Landmark can say about itself.
pub trait Landmark {
    /// Stable catalog id.
    fn id(&self) -> &CatalogId;
    /// Normalized kind.
    fn kind(&self) -> LandmarkKind;
    /// Localized public name.
    fn name(&self) -> &str;
    /// Short reviewed description, `None` when none was reviewed.
    fn description(&self) -> Option<&str>;
    /// Validated WGS84 position.
    fn position(&self) -> GeoCoordinate;
    /// Optional 3D model.
    fn model(&self) -> Option<&ModelAsset>;
}

/// A Landmark with a monument classification.
pub trait Monument: Landmark {
    /// Which monument it is.
    fn monument_kind(&self) -> MonumentKind;
}

/// The small, localized public projection of one catalog entry, with its
/// provenance and immutable content revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, try_from = "LandmarkSummaryWire")]
pub struct LandmarkSummary {
    id: CatalogId,
    kind: LandmarkKind,
    locale: String,
    name: String,
    description: Option<String>,
    position: GeoCoordinate,
    model: Option<ModelAsset>,
    sources: Vec<String>,
    revision: DecimalU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LandmarkSummaryWire {
    id: CatalogId,
    kind: LandmarkKind,
    locale: String,
    name: String,
    description: Option<String>,
    position: GeoCoordinate,
    model: Option<ModelAsset>,
    sources: Vec<String>,
    revision: DecimalU64,
}

/// The fields of a summary, before validation.
#[derive(Debug, Clone)]
pub struct LandmarkSummaryParts {
    /// Stable catalog id.
    pub id: CatalogId,
    /// Normalized kind.
    pub kind: LandmarkKind,
    /// Language tag of `name` and `description`, e.g. `uk-UA`.
    pub locale: String,
    /// Localized public name.
    pub name: String,
    /// Short reviewed description, or `None`.
    pub description: Option<String>,
    /// Validated position.
    pub position: GeoCoordinate,
    /// Optional 3D model.
    pub model: Option<ModelAsset>,
    /// Source or citation references, sorted and unique on the wire.
    pub sources: Vec<String>,
    /// Immutable content revision.
    pub revision: u64,
}

fn plain_text(text: &str, max: usize) -> bool {
    let chars = text.chars().count();
    chars > 0 && chars <= max && text.trim() == text && !text.chars().any(char::is_control)
}

fn is_locale(tag: &str) -> bool {
    tag.len() <= LOCALE_MAX
        && tag.split('-').enumerate().all(|(index, part)| {
            let len_ok = if index == 0 {
                (2..=3).contains(&part.len())
            } else {
                (2..=8).contains(&part.len())
            };
            len_ok
                && part.bytes().all(|b| b.is_ascii_alphanumeric())
                && (index > 0 || part.bytes().all(|b| b.is_ascii_lowercase()))
        })
}

fn is_source_ref(source: &str) -> bool {
    (1..=SOURCE_REF_MAX).contains(&source.len())
        && source
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>' | b'"' | b'\\'))
}

impl LandmarkSummary {
    /// Validates a summary.
    ///
    /// # Errors
    ///
    /// Returns the first [`WorldContentError`] found. Sources must be sorted
    /// and unique, so one summary has one canonical wire form.
    pub fn new(parts: LandmarkSummaryParts) -> Result<Self, WorldContentError> {
        if !is_locale(&parts.locale) {
            return Err(WorldContentError::Locale);
        }
        if !plain_text(&parts.name, LANDMARK_NAME_MAX) {
            return Err(WorldContentError::Name);
        }
        if let Some(description) = &parts.description
            && !plain_text(description, LANDMARK_DESCRIPTION_MAX)
        {
            return Err(WorldContentError::Description);
        }
        if parts.sources.len() > SOURCES_MAX
            || !parts.sources.iter().all(|source| is_source_ref(source))
            || !parts.sources.windows(2).all(|pair| pair[0] < pair[1])
        {
            return Err(WorldContentError::Source);
        }
        Ok(Self {
            id: parts.id,
            kind: parts.kind,
            locale: parts.locale,
            name: parts.name,
            description: parts.description,
            position: parts.position,
            model: parts.model,
            sources: parts.sources,
            revision: DecimalU64::new(parts.revision),
        })
    }

    /// Language tag of the localized text.
    #[must_use]
    pub fn locale(&self) -> &str {
        &self.locale
    }

    /// Source or citation references.
    #[must_use]
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Immutable content revision; caches key on `id + locale + revision`.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision.get()
    }
}

impl TryFrom<LandmarkSummaryWire> for LandmarkSummary {
    type Error = WorldContentError;
    fn try_from(wire: LandmarkSummaryWire) -> Result<Self, Self::Error> {
        Self::new(LandmarkSummaryParts {
            id: wire.id,
            kind: wire.kind,
            locale: wire.locale,
            name: wire.name,
            description: wire.description,
            position: wire.position,
            model: wire.model,
            sources: wire.sources,
            revision: wire.revision.get(),
        })
    }
}

impl Landmark for LandmarkSummary {
    fn id(&self) -> &CatalogId {
        &self.id
    }
    fn kind(&self) -> LandmarkKind {
        self.kind
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
    fn position(&self) -> GeoCoordinate {
        self.position
    }
    fn model(&self) -> Option<&ModelAsset> {
        self.model.as_ref()
    }
}

/// A summary whose kind is a monument kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonumentSummary {
    landmark: LandmarkSummary,
    monument_kind: MonumentKind,
}

impl TryFrom<LandmarkSummary> for MonumentSummary {
    type Error = WorldContentError;
    fn try_from(summary: LandmarkSummary) -> Result<Self, Self::Error> {
        let monument_kind = summary
            .kind
            .monument_kind()
            .ok_or(WorldContentError::NotAMonument)?;
        Ok(Self {
            landmark: summary,
            monument_kind,
        })
    }
}

impl MonumentSummary {
    /// The underlying Landmark summary.
    #[must_use]
    pub const fn landmark(&self) -> &LandmarkSummary {
        &self.landmark
    }
}

impl Landmark for MonumentSummary {
    fn id(&self) -> &CatalogId {
        self.landmark.id()
    }
    fn kind(&self) -> LandmarkKind {
        self.landmark.kind()
    }
    fn name(&self) -> &str {
        self.landmark.name()
    }
    fn description(&self) -> Option<&str> {
        self.landmark.description()
    }
    fn position(&self) -> GeoCoordinate {
        self.landmark.position()
    }
    fn model(&self) -> Option<&ModelAsset> {
        self.landmark.model()
    }
}

impl Monument for MonumentSummary {
    fn monument_kind(&self) -> MonumentKind {
        self.monument_kind
    }
}

/// A reference to a chance-find Artifact by its existing canonical id.
///
/// Only a reference: it grants no pickup and is not a Landmark.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ArtifactRef(String);

impl ArtifactRef {
    /// Validates a canonical `art:seg:...` id.
    ///
    /// # Errors
    ///
    /// Returns [`WorldContentError::ArtifactId`] for anything else.
    pub fn new(id: &str) -> Result<Self, WorldContentError> {
        artifact_segment(id)
            .map(|_| Self(id.to_owned()))
            .ok_or(WorldContentError::ArtifactId)
    }

    /// The artifact id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ArtifactRef {
    type Error = WorldContentError;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(&id)
    }
}

impl From<ArtifactRef> for String {
    fn from(id: ArtifactRef) -> Self {
        id.0
    }
}

/// One item of world content: a Landmark or an Artifact, never both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorldContent {
    /// A catalog Landmark summary.
    Landmark {
        /// The summary.
        landmark: LandmarkSummary,
    },
    /// A chance-find Artifact reference.
    Artifact {
        /// The artifact id.
        artifact: ArtifactRef,
    },
}

#[cfg(test)]
mod tests;
