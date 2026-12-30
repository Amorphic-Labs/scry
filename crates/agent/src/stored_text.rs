//! The text the raw tables keep for a list or map: OTLP nests values, and the collector's
//! ClickHouse exporter writes each body and attribute as one string, a nested one as the JSON of
//! pdata v1.70.0's `Value.AsString`.

use std::collections::BTreeMap;
use std::io;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{ArrayValue, KeyValueList};
use serde::ser::{Error as _, Serialize, Serializer};
use serde_json::ser::Formatter;

/// The text the exporter stores the list or map `value` as, byte for byte; `None` for a value that
/// is neither, and for one holding a NaN or an infinity, of which the exporter stores nothing.
pub(crate) fn stored_text(value: &Value) -> Option<String> {
    let (Value::ArrayValue(_) | Value::KvlistValue(_)) = value else {
        return None;
    };
    let mut json = Vec::new();
    Nested(Some(value))
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut json, GoJson,
        ))
        .ok()?;
    let json = String::from_utf8(json).expect("JSON of UTF-8 strings is UTF-8");
    // Go escapes these two, and they stand only inside the JSON's strings.
    Some(
        json.replace('\u{2028}', r"\u2028")
            .replace('\u{2029}', r"\u2029"),
    )
}

/// A value inside a list or map, or the list or map itself, serialized as pdata's `AsRaw` hands it
/// to Go's JSON encoder.
// It recurses once per level: the receiver's decoders refuse a request past 100 nested protobuf
// messages or 128 nested JSON values, so a value is under 50 levels deep.
struct Nested<'a>(Option<&'a Value>);

impl Serialize for Nested<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            // pdata reads a string by reference, which only profiles hold, as no value.
            None | Some(Value::StringValueStrindex(_)) => serializer.serialize_unit(),
            Some(Value::StringValue(text)) => serializer.serialize_str(text),
            Some(Value::BoolValue(flag)) => serializer.serialize_bool(*flag),
            Some(Value::IntValue(number)) => serializer.serialize_i64(*number),
            Some(Value::DoubleValue(number)) if number.is_finite() => {
                serializer.serialize_f64(*number)
            }
            Some(Value::DoubleValue(_)) => Err(S::Error::custom("JSON has no such number")),
            // pdata copies empty bytes to a nil slice.
            Some(Value::BytesValue(bytes)) if bytes.is_empty() => serializer.serialize_unit(),
            Some(Value::BytesValue(bytes)) => serializer.serialize_str(&STANDARD.encode(bytes)),
            Some(Value::ArrayValue(ArrayValue { values })) => {
                serializer.collect_seq(values.iter().map(|value| Self(value.value.as_ref())))
            }
            Some(Value::KvlistValue(KeyValueList { values })) => {
                // A Go map keeps a repeated key's last value, and its JSON sorts the keys.
                let entries: BTreeMap<&str, Nested<'_>> = values
                    .iter()
                    .map(|entry| {
                        let value = entry.value.as_ref().and_then(|value| value.value.as_ref());
                        (entry.key.as_str(), Nested(value))
                    })
                    .collect();
                serializer.collect_map(entries)
            }
        }
    }
}

/// `serde_json`'s compact JSON with numbers as Go's encoder writes them.
struct GoJson;

impl Formatter for GoJson {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        // Go writes every digit from 1e-6 up to 1e21, and past them an exponent with its sign. Where
        // two shortest decimals are equally near the number, Go may end in the other digit, which
        // moves no byte range.
        match value.abs() {
            0.0 | 1e-6..1e21 => write!(writer, "{value}"),
            1e21.. => writer.write_all(format!("{value:e}").replace('e', "e+").as_bytes()),
            _ => write!(writer, "{value:e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, KeyValueList};

    use super::stored_text;

    fn any(value: Value) -> AnyValue {
        AnyValue { value: Some(value) }
    }

    fn list(values: impl IntoIterator<Item = Value>) -> Value {
        Value::ArrayValue(ArrayValue {
            values: values.into_iter().map(any).collect(),
        })
    }

    fn map<const N: usize>(entries: [(&str, Value); N]) -> Value {
        let values = entries.map(|(key, value)| KeyValue {
            key: key.to_owned(),
            value: Some(any(value)),
            ..KeyValue::default()
        });
        Value::KvlistValue(KeyValueList {
            values: values.into(),
        })
    }

    fn string(text: &str) -> Value {
        Value::StringValue(text.to_owned())
    }

    /// Each expected text is what pdata v1.70.0's `Value.AsString` returned for the value.
    #[test]
    fn a_nested_value_reads_as_the_exporter_stores_it() {
        let numbers = [
            0.0, -0.0, 1.0, -2.5, 1e20, 1e21, 1.5e300, 1e-6, 1.5e-7, 5e-324,
        ];
        for (value, stored) in [
            (list([]), "[]"),
            (map([]), "{}"),
            (
                list([
                    Value::BoolValue(true),
                    Value::IntValue(-7),
                    Value::BytesValue(vec![0xff, 0xfe]),
                    Value::BytesValue(vec![]),
                    list([string("inner")]),
                ]),
                r#"[true,-7,"//4=",null,["inner"]]"#,
            ),
            (
                list(numbers.map(Value::DoubleValue)),
                "[0,-0,1,-2.5,100000000000000000000,1e+21,1.5e+300,0.000001,1.5e-7,5e-324]",
            ),
            (
                map([
                    ("b", string("first")),
                    ("B", Value::IntValue(1)),
                    ("b", string("last")),
                    ("a", map([])),
                ]),
                r#"{"B":1,"a":{},"b":"last"}"#,
            ),
            (
                list([string(
                    "<a href=\"/\">&\\ \n\t\u{8}\u{c}\u{1b}\u{7f}é\u{2028}",
                )]),
                concat!(
                    r#"["<a href=\"/\">&\\ \n\t\b\f\u001b"#,
                    "\u{7f}é",
                    r#"\u2028"]"#
                ),
            ),
        ] {
            assert_eq!(stored_text(&value).as_deref(), Some(stored));
        }
    }

    #[test]
    fn a_value_with_no_json_of_its_own_has_no_text() {
        assert_eq!(stored_text(&string("plain")), None);
        assert_eq!(stored_text(&list([Value::DoubleValue(f64::NAN)])), None);
    }
}
