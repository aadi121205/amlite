use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A playable track, as reported by the engine's `Item` or built from an API resource.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackInfo {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub album: String,
    /// Artwork template URL containing `{w}` and `{h}`.
    pub artwork_url: String,
    pub duration_ms: u64,
    pub isrc: String,
    pub genres: Vec<String>,
    pub artist_id: String,
    pub album_id: String,
    /// Catalog id of a library song (`i.…` ids); empty when `id` is already a catalog id.
    #[serde(default)]
    pub catalog_id: String,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

impl TrackInfo {
    /// Build from an engine `Item` object (see docs/ARCHITECTURE.md).
    pub fn from_item(v: &Value) -> Self {
        TrackInfo {
            id: s(v, "id"),
            name: s(v, "name"),
            artist: s(v, "artist"),
            album: s(v, "album"),
            artwork_url: s(v, "artworkUrl"),
            duration_ms: v.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
            isrc: s(v, "isrc"),
            genres: v
                .get("genres")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|g| g.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            artist_id: s(v, "artistId"),
            album_id: s(v, "albumId"),
            catalog_id: s(v, "catalogId"),
        }
    }

    /// Build from an Apple Music API resource (`{"id":..,"type":"songs","attributes":{..}}`).
    pub fn from_resource(r: &Value) -> Self {
        let a = r.get("attributes").cloned().unwrap_or(Value::Null);
        let rel_id = |rel: &str| {
            r.pointer(&format!("/relationships/{rel}/data/0/id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        // Library songs carry the catalog id in playParams.catalogId.
        TrackInfo {
            id: s(r, "id"),
            name: s(&a, "name"),
            artist: s(&a, "artistName"),
            album: s(&a, "albumName"),
            artwork_url: a.pointer("/artwork/url").and_then(Value::as_str).unwrap_or_default().to_string(),
            duration_ms: a.get("durationInMillis").and_then(Value::as_u64).unwrap_or(0),
            isrc: s(&a, "isrc"),
            genres: a
                .get("genreNames")
                .and_then(Value::as_array)
                .map(|x| x.iter().filter_map(|g| g.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            artist_id: rel_id("artists"),
            album_id: rel_id("albums"),
            catalog_id: a
                .pointer("/playParams/catalogId")
                .and_then(Value::as_str)
                .filter(|c| *c != s(r, "id"))
                .unwrap_or_default()
                .to_string(),
        }
    }

    /// The id to use with catalog / ratings / library-add endpoints: the catalog id when the
    /// song is known in the catalog, else `id`.
    pub fn catalog_or_id(&self) -> &str {
        if self.catalog_id.is_empty() { &self.id } else { &self.catalog_id }
    }

    pub fn artwork(&self, size: u32) -> String {
        self.artwork_url
            .replace("{w}", &size.to_string())
            .replace("{h}", &size.to_string())
            .replace("{f}", "jpg")
    }
}
