//! Sparse provider denials retain identity without inventing track metadata.

use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;

use super::unavailable_track_uri;

/// One raw track row. A definite denial may omit the display and content fields
/// required for a playable track. Every other row keeps the normal wire schema.
#[derive(Debug)]
pub(crate) enum TrackObservation<T> {
    Track(T),
    Unavailable(String),
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for TrackObservation<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = UniqueValue::deserialize(deserializer)?.0;
        if let Some(uri) = unavailable_track_uri(&value) {
            if value.get("id").is_some_and(|id| {
                !id.is_null() && id.as_str() != uri.strip_prefix("spotify:track:")
            }) {
                return Err(serde::de::Error::custom(
                    "unavailable track has inconsistent identities",
                ));
            }
            return Ok(Self::Unavailable(uri.to_owned()));
        }
        serde_json::from_value(value)
            .map(Self::Track)
            .map_err(serde::de::Error::custom)
    }
}

// Buffering through Value directly would erase duplicate fields that the
// typed track decoders reject. Retain that rejection at every nested object.
struct UniqueValue(Value);

impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Value;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("JSON track metadata without duplicate object fields")
            }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Value, E> {
                Ok(Value::Bool(value))
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Value, E> {
                Ok(Value::from(value))
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Value, E> {
                Ok(Value::from(value))
            }

            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Value, E> {
                serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .ok_or_else(|| E::custom("invalid number in track metadata"))
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Value, E> {
                Ok(Value::String(value.to_owned()))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Value, E> {
                Ok(Value::String(value))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueValue(value)) = sequence.next_element()? {
                    values.push(value);
                }
                Ok(Value::Array(values))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Value, A::Error> {
                let mut values = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(serde::de::Error::custom(
                            "duplicate field in track metadata",
                        ));
                    }
                    values.insert(key, map.next_value::<UniqueValue>()?.0);
                }
                Ok(Value::Object(values))
            }
        }

        deserializer.deserialize_any(Visitor).map(Self)
    }
}

impl<T> TrackObservation<T> {
    pub(crate) fn unavailable_uri(&self) -> Option<&str> {
        match self {
            Self::Track(_) => None,
            Self::Unavailable(uri) => Some(uri),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{FullTrack, SimplifiedTrack};
    use serde_json::json;

    const URI: &str = "spotify:track:ObservedTrack";

    #[test]
    fn sparse_denials_need_no_playable_metadata_on_either_track_shape() {
        for denial in [
            json!({ "uri": URI, "is_playable": false }),
            json!({ "uri": URI, "restrictions": { "reason": "market" } }),
            json!({ "uri": URI, "album": { "restrictions": { "reason": "product" } } }),
            json!({ "uri": URI, "id": "ObservedTrack", "is_playable": false }),
            json!({ "uri": URI, "id": null, "restrictions": { "reason": "future-reason" } }),
        ] {
            let full: TrackObservation<FullTrack> = serde_json::from_value(denial.clone()).unwrap();
            let simplified: TrackObservation<SimplifiedTrack> =
                serde_json::from_value(denial).unwrap();
            assert_eq!(full.unavailable_uri(), Some(URI));
            assert_eq!(simplified.unavailable_uri(), Some(URI));
        }
    }

    #[test]
    fn ambiguous_or_malformed_rows_are_not_sparse_denials() {
        for value in [
            Value::Null,
            json!({ "uri": URI }),
            json!({ "uri": URI, "is_playable": true }),
            json!({ "uri": URI, "is_playable": "false" }),
            json!({ "uri": URI, "is_playable": false, "id": "AnotherTrack" }),
            json!({ "uri": URI, "is_playable": false, "type": "episode" }),
            json!({ "uri": URI, "is_playable": false, "is_local": true }),
            json!({ "uri": URI, "is_playable": false, "is_local": null }),
            json!({ "uri": URI, "restrictions": { "reason": 42 } }),
            json!({ "uri": URI, "restrictions": "market" }),
            json!({ "uri": "spotify:track:", "is_playable": false }),
            json!({ "uri": "spotify:track:bad/identity", "is_playable": false }),
        ] {
            assert!(
                serde_json::from_value::<TrackObservation<FullTrack>>(value.clone()).is_err(),
                "{value}"
            );
            assert!(
                serde_json::from_value::<TrackObservation<SimplifiedTrack>>(value.clone()).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn playable_metadata_still_requires_an_explicit_content_flag() {
        let mut value = json!({
            "uri": URI, "name": "Observed song", "album": { "name": "Observed album" }
        });
        for flag in [
            None,
            Some(Value::Null),
            Some(json!("false")),
            Some(json!(0)),
        ] {
            if let Some(flag) = flag {
                value["explicit"] = flag;
            }
            assert!(serde_json::from_value::<TrackObservation<FullTrack>>(value.clone()).is_err());
        }
        for explicit in [false, true] {
            value["explicit"] = json!(explicit);
            let row: TrackObservation<FullTrack> = serde_json::from_value(value.clone()).unwrap();
            let TrackObservation::Track(track) = row else {
                panic!("complete track metadata must remain a track");
            };
            assert_eq!(track.explicit, explicit);
            assert_eq!(track.uri, URI);
        }
    }

    #[test]
    fn duplicate_fields_cannot_be_erased_by_buffering_track_metadata() {
        for raw in [
            r#"{"id":"OtherTrack","id":"ObservedTrack","uri":"spotify:track:ObservedTrack","is_playable":false}"#,
            r#"{"uri":"spotify:track:OtherTrack","uri":"spotify:track:ObservedTrack","is_playable":false}"#,
            r#"{"uri":"spotify:track:ObservedTrack","is_playable":true,"is_playable":false}"#,
            r#"{"uri":"spotify:track:ObservedTrack","restrictions":{"reason":17,"reason":"market"}}"#,
            r#"{"uri":"spotify:track:ObservedTrack","album":{"restrictions":null,"restrictions":{"reason":"market"}}}"#,
            r#"{"uri":"spotify:track:ObservedTrack","name":"First","name":"Second","album":{"name":"Album"},"explicit":false}"#,
            r#"{"uri":"spotify:track:ObservedTrack","name":"Song","album":{"name":"First","name":"Second"},"explicit":false}"#,
            r#"{"uri":"spotify:track:ObservedTrack","name":"Song","album":{"name":"Album"},"artists":[{"name":"First","name":"Second"}],"explicit":false}"#,
        ] {
            assert!(
                serde_json::from_str::<TrackObservation<FullTrack>>(raw).is_err(),
                "{raw}"
            );
            assert!(
                serde_json::from_str::<TrackObservation<SimplifiedTrack>>(raw).is_err(),
                "{raw}"
            );
        }
    }
}
