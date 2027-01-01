//! Leaving out deleted sessions' records and tagging secrets before a record leaves the host. The local profile adds one `scry.secret.*`
//! attribute per match, beside the attributes it names, and never alters what is stored of the
//! record. A sanitized request carries the values it tagged and those it left untagged because
//! config ignores them, which the agent counts once the collector takes the request.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::thread;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue};
use opentelemetry_proto::tonic::resource::v1::Resource;
use scry_sanitizer::{Policy, TaggedField, ValueScan};
use tokio::sync::oneshot;
use tracing::instrument;

use crate::envelope::string_attribute;
use crate::report::{Counts, UncountedValues};
use crate::stored_text::stored_text;
use crate::withheld::Withheld;

/// The sanitize policy and the thread that scans with it, which the receivers and the delivery
/// share.
#[derive(Clone, Debug)]
pub(crate) struct Sanitizer {
    policy: Arc<Policy>,
    withheld: Withheld,
    /// One thread runs every scan, in turn, for as long as the sanitizer lasts. For each thread
    /// that ever scans, the rules' regexes keep about 10 MiB of matching state, and the blocking
    /// pool, whose threads come and go, made them keep up to nine copies. One thread reads about
    /// 65 MB/s of transcripts, and at worst a scan holds up the next for about 2 s per 8 MiB.
    scans: mpsc::Sender<Scan>,
}

type Scan = Box<dyn FnOnce() + Send>;

/// A request with its secrets tagged, and the values its scan tagged and suppressed, which are
/// lost uncounted if it is dropped unsent.
#[derive(Debug)]
#[must_use]
pub(crate) struct Sanitized<R> {
    pub(crate) request: R,
    pub(crate) values: UncountedValues,
}

impl<R> Sanitized<R> {
    /// Sends the request with `send` and counts its values in `counts` once `send` succeeds, so
    /// a request the collector refuses counts nothing and one sent again counts once.
    pub(crate) async fn send<E>(
        self,
        counts: &Counts,
        send: impl AsyncFnOnce(R) -> Result<(), E>,
    ) -> Result<(), E> {
        let Self { request, values } = self;
        send(request).await?;
        counts.count_values(values);
        Ok(())
    }
}

impl Sanitizer {
    pub(crate) fn new(policy: Arc<Policy>) -> Self {
        let (scans, queue) = mpsc::channel::<Scan>();
        thread::spawn(move || {
            for scan in queue {
                // A panicking scan loses its result, which panics its caller; the rest still run.
                let _ = catch_unwind(AssertUnwindSafe(scan));
            }
        });
        Self {
            policy,
            withheld: Withheld::default(),
            scans,
        }
    }

    /// The sanitizer, leaving out of every request what belongs to a session `withheld` lists.
    pub(crate) fn withholding(self, withheld: Withheld) -> Self {
        Self { withheld, ..self }
    }

    /// Leaves out deleted sessions' logs and tags the secrets in every resource's attributes and
    /// every other log's body and attributes, off the async runtime.
    #[instrument(name = "sanitize", skip_all, fields(signal = "logs"))]
    pub(crate) async fn logs(
        &self,
        mut request: ExportLogsServiceRequest,
    ) -> Sanitized<ExportLogsServiceRequest> {
        let (policy, withheld) = (Arc::clone(&self.policy), self.withheld.clone());
        self.scan(move || {
            withheld.leave_out_logs(&mut request);
            let mut values = UncountedValues::default();
            for resource_logs in &mut request.resource_logs {
                tag_resource(&policy, resource_logs.resource.as_mut(), &mut values);
                let records = resource_logs
                    .scope_logs
                    .iter_mut()
                    .flat_map(|scope| &mut scope.log_records);
                for record in records {
                    let body = record.body.as_mut().map(|body| (TaggedField::Body, body));
                    let fields = body.into_iter().chain(fields(&mut record.attributes));
                    let tags = tags(&policy, fields, &mut values);
                    record.attributes.extend(tags);
                }
            }
            Sanitized { request, values }
        })
        .await
    }

    /// Leaves out deleted sessions' spans and tags the secrets in the attributes of every resource,
    /// other span and span event, off the async runtime.
    #[instrument(name = "sanitize", skip_all, fields(signal = "traces"))]
    pub(crate) async fn traces(
        &self,
        mut request: ExportTraceServiceRequest,
    ) -> Sanitized<ExportTraceServiceRequest> {
        let (policy, withheld) = (Arc::clone(&self.policy), self.withheld.clone());
        self.scan(move || {
            withheld.leave_out_spans(&mut request);
            let mut values = UncountedValues::default();
            for resource_spans in &mut request.resource_spans {
                tag_resource(&policy, resource_spans.resource.as_mut(), &mut values);
                let spans = resource_spans
                    .scope_spans
                    .iter_mut()
                    .flat_map(|scope| &mut scope.spans);
                for span in spans {
                    tag_attributes(&policy, &mut span.attributes, &mut values);
                    for event in &mut span.events {
                        tag_attributes(&policy, &mut event.attributes, &mut values);
                    }
                }
            }
            Sanitized { request, values }
        })
        .await
    }

    /// Leaves out deleted sessions' points and tags the secrets in every resource's attributes, off
    /// the async runtime, and none in a data point: a new attribute would change the point's series.
    #[instrument(name = "sanitize", skip_all, fields(signal = "metrics"))]
    pub(crate) async fn metrics(
        &self,
        mut request: ExportMetricsServiceRequest,
    ) -> Sanitized<ExportMetricsServiceRequest> {
        let (policy, withheld) = (Arc::clone(&self.policy), self.withheld.clone());
        self.scan(move || {
            withheld.leave_out_points(&mut request);
            let mut values = UncountedValues::default();
            for resource_metrics in &mut request.resource_metrics {
                tag_resource(&policy, resource_metrics.resource.as_mut(), &mut values);
            }
            Sanitized { request, values }
        })
        .await
    }

    /// Runs `scan` once the scans before it end. A scan whose caller stops waiting runs to its end
    /// if it has started, and not at all if it hasn't.
    pub(crate) async fn scan<T: Send + 'static>(
        &self,
        scan: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (done, result) = oneshot::channel();
        self.scans
            .send(Box::new(move || {
                if !done.is_closed() {
                    // The caller may stop waiting while the scan runs.
                    let _ = done.send(scan());
                }
            }))
            .expect("the scan thread lasts as long as the sanitizer");
        result.await.expect("scanning never panics")
    }
}

/// Tags the secrets in `resource`'s attributes, which its sender's user may set
/// (`OTEL_RESOURCE_ATTRIBUTES`) and a process detector fills with its command line.
// shortcut: a secret purge reads a resource's tag but masks no copy in a resource. ClickHouse
// refuses to update `ResourceAttributes`, which the raw tables' `tenant_id` and `stream` key
// columns are computed from, and a resource's secret sits on every record of its process, where the
// purge masks one record per update. The tag masks it in each content row, no API serves raw, and a
// session purge deletes such records whole, but nothing removes a record of no session, such as a
// Codex metric. Before a raw table is served, let the purge mask a resource once for all its
// records.
// shortcut: a scope's or a span link's attributes, a span's status message and the names of
// scopes, spans and events aren't scanned, and bytes inside a list or map are scanned as the base64
// they are stored as, so a secret in one stays in raw, untagged and out of a secret purge's reach.
// Libraries write most of these texts, but a `tracing` event's name is its message, which can hold
// a secret. A tag can name a body or an attribute alone, and no API serves raw. Before a raw table
// is served, let a tag name these too.
fn tag_resource(policy: &Policy, resource: Option<&mut Resource>, values: &mut UncountedValues) {
    if let Some(resource) = resource {
        tag_attributes(policy, &mut resource.attributes, values);
    }
}

/// Adds to `attributes` the tags of the secrets in them.
fn tag_attributes(policy: &Policy, attributes: &mut Vec<KeyValue>, values: &mut UncountedValues) {
    let tags = tags(policy, fields(attributes), values);
    attributes.extend(tags);
}

/// One tag per match across `fields` whose value config doesn't ignore, numbered from 0 so no two
/// share a key; each match is added to `values`, as tagged or suppressed. A list or map holding a
/// tagged match becomes the text it is stored as, so the tag's range names the secret there.
fn tags<'a>(
    policy: &Policy,
    fields: impl Iterator<Item = (TaggedField<'a>, &'a mut AnyValue)>,
    values: &mut UncountedValues,
) -> Vec<KeyValue> {
    let mut tags = Vec::new();
    for (field, AnyValue { value }) in fields {
        let Some(sent) = value else {
            continue;
        };
        // Scanned whole, since a rule may need the key beside the value, as in `{"password":"…"}`.
        let nested = stored_text(sent);
        let text = match (&nested, &*sent) {
            (Some(text), _) | (None, Value::StringValue(text)) => text.as_bytes(),
            (None, Value::BytesValue(bytes)) => bytes,
            _ => continue,
        };
        let ValueScan { tagged, suppressed } = policy.scan_values(text);
        if let Some(text) = nested
            && !tagged.is_empty()
        {
            *sent = Value::StringValue(text);
        }
        values
            .suppressed
            .extend(suppressed.into_iter().map(|hit| hit.rule));
        for (hit, fingerprint) in tagged {
            let (key, value) = hit.to_attribute(field, tags.len());
            tags.push(string_attribute(&key, &value));
            values.tagged.push((hit.rule, fingerprint));
        }
    }
    tags
}

/// Each attribute that has a value, by key.
fn fields(attributes: &mut [KeyValue]) -> impl Iterator<Item = (TaggedField<'_>, &mut AnyValue)> {
    attributes.iter_mut().filter_map(|attribute| {
        let KeyValue { key, value, .. } = attribute;
        Some((TaggedField::Attribute(key), value.as_mut()?))
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, any_value};
    use opentelemetry_proto::tonic::trace::v1::span::Event;
    use prost::Message as _;
    use scry_sanitizer::{HOST_SECRET, Policy, SecretFingerprint, TaggedField, TaggedText};
    use serde_json::json;

    use super::Sanitizer;
    use crate::report::{Counts, UncountedValues, ValuesByRule};
    use crate::tests::{SECRET, gauge_request, log_request, span_request};

    fn string_value(text: &str) -> AnyValue {
        AnyValue {
            value: Some(any_value::Value::StringValue(text.to_owned())),
        }
    }

    /// A list of `inner` alone.
    fn list_of(inner: AnyValue) -> AnyValue {
        AnyValue {
            value: Some(any_value::Value::ArrayValue(ArrayValue {
                values: vec![inner],
            })),
        }
    }

    /// The attribute `key` holding a list of a list of the test secret.
    fn nested_secret(key: &str) -> KeyValue {
        KeyValue {
            key: key.to_owned(),
            value: Some(list_of(list_of(string_value(SECRET)))),
            ..KeyValue::default()
        }
    }

    /// The text `value` is stored as, which a list or map may only leave the agent as once a tag
    /// names a range of it.
    fn text(value: Option<&AnyValue>) -> String {
        match value.and_then(|value| value.value.as_ref()) {
            Some(any_value::Value::StringValue(text)) => text.clone(),
            other => panic!("not sent as text: {other:?}"),
        }
    }

    fn stored(attributes: &[KeyValue]) -> BTreeMap<String, String> {
        attributes
            .iter()
            .map(|attribute| (attribute.key.clone(), text(attribute.value.as_ref())))
            .collect()
    }

    /// A match config ignores is counted suppressed and takes no tag, and the tags after it
    /// still number from 0 without a gap.
    #[test]
    fn an_ignored_value_is_suppressed_and_the_rest_are_tagged_in_order() {
        let (kept, ignored) = ("kept-host-secret-value", "ignored-host-secret-value");
        let policy = Policy::local_on_host(
            &[kept, ignored],
            &[SecretFingerprint::of(ignored.as_bytes())],
        );
        let mut values = UncountedValues::default();
        let mut body = string_value(&format!("{ignored} {kept}"));
        let mut note = string_value(kept);
        let fields = [
            (TaggedField::Body, &mut body),
            (TaggedField::Attribute("note"), &mut note),
        ];

        let tags: Vec<(String, String)> = super::tags(&policy, fields.into_iter(), &mut values)
            .into_iter()
            .map(|tag| {
                let Some(any_value::Value::StringValue(value)) = tag.value.and_then(|v| v.value)
                else {
                    panic!("a tag is a string");
                };
                (tag.key, value)
            })
            .collect();

        let at = ignored.len() + 1;
        assert_eq!(
            tags,
            [
                (
                    "scry.secret.0".to_owned(),
                    format!("{HOST_SECRET} {at}..{} Body", at + kept.len())
                ),
                (
                    "scry.secret.1".to_owned(),
                    format!("{HOST_SECRET} 0..{} note", kept.len())
                ),
            ]
        );
        let counts = Counts::default();
        counts.count_values(values);
        let by_rule = |count| [(Box::from(HOST_SECRET), count)].into();
        assert_eq!(
            counts.values_by_rule(),
            ValuesByRule {
                tagged: by_rule(2),
                distinct_tagged: by_rule(1),
                suppressed: by_rule(1),
            }
        );
    }

    /// The key beside a value counts, as a rule may need it, and a tag's range counts the
    /// backslashes JSON writes before it.
    #[tokio::test]
    async fn a_secret_in_a_list_or_map_is_tagged_in_the_text_it_is_stored_as() {
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
        // Not a literal, so no secret-shaped text sits in the source.
        let password = ["q7Rk2", "Vx9Zt4", "Lm8Wp3", "Bn6"].concat();
        assert_eq!(Policy::local().scan(password.as_bytes()), []);
        for (value, expected, secret) in [
            (
                json!({"arrayValue": {"values": [
                    {"stringValue": "--key"},
                    {"arrayValue": {"values": [{"stringValue": SECRET}]}},
                ]}}),
                format!(r#"["--key",["{SECRET}"]]"#),
                SECRET,
            ),
            (
                json!({"kvlistValue": {"values": [
                    {"key": "user", "value": {"stringValue": "ada"}},
                    {"key": "login", "value": {"kvlistValue": {"values": [
                        {"key": "password", "value": {"stringValue": password}},
                    ]}}},
                ]}}),
                format!(r#"{{"login":{{"password":"{password}"}},"user":"ada"}}"#),
                &password,
            ),
            (
                json!({"arrayValue": {"values": [
                    {"stringValue": format!("a \"b\" \\ é <c>\n{SECRET}\n")},
                ]}}),
                format!(r#"["a \"b\" \\ é <c>\n{SECRET}\n"]"#),
                SECRET,
            ),
        ] {
            let value: AnyValue = serde_json::from_value(value).expect("an OTLP value");
            let mut request = log_request("test-harness", &[""]);
            let record = &mut request.resource_logs[0].scope_logs[0].log_records[0];
            record.body = Some(value.clone());
            record.attributes.push(KeyValue {
                key: "arguments".to_owned(),
                value: Some(value),
                ..KeyValue::default()
            });

            let sanitized = sanitizer.logs(request).await.request;

            let record = &sanitized.resource_logs[0].scope_logs[0].log_records[0];
            let (attributes, body) = (stored(&record.attributes), text(record.body.as_ref()));
            assert_eq!(body, expected);
            assert_eq!(attributes["arguments"], expected);
            let tagged: Vec<&str> = TaggedText::in_log(&attributes, &body)
                .map(|tagged| tagged.text)
                .collect();
            assert_eq!(tagged, [secret, secret]);
        }
    }

    #[tokio::test]
    async fn a_nested_secret_is_tagged_in_a_span_its_events_and_every_signals_resource() {
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
        // The key Node's process detector gives a command line's arguments.
        let command_args = || nested_secret("process.command_args");
        let mut logs = log_request("test-harness", &["plain"]);
        let mut spans = span_request("test-harness", vec![nested_secret("arguments")]);
        let mut gauge = gauge_request("test-harness", vec![]);
        for resource in [
            &mut logs.resource_logs[0].resource,
            &mut spans.resource_spans[0].resource,
            &mut gauge.resource_metrics[0].resource,
        ] {
            let resource = resource.as_mut().expect("a resource");
            resource.attributes.push(command_args());
        }
        spans.resource_spans[0].scope_spans[0].spans[0]
            .events
            .push(Event {
                attributes: vec![nested_secret("output")],
                ..Event::default()
            });

        let logs = sanitizer.logs(logs).await.request;
        let spans = sanitizer.traces(spans).await.request;
        let gauge = sanitizer.metrics(gauge).await.request;

        let span = &spans.resource_spans[0].scope_spans[0].spans[0];
        let resources = [
            &logs.resource_logs[0].resource,
            &spans.resource_spans[0].resource,
            &gauge.resource_metrics[0].resource,
        ]
        .map(|resource| &resource.as_ref().expect("a resource").attributes);
        for attributes in resources
            .into_iter()
            .chain([&span.attributes, &span.events[0].attributes])
        {
            let attributes = stored(attributes);
            let tagged: Vec<&str> = TaggedText::in_attributes(&attributes)
                .map(|tagged| tagged.text)
                .collect();
            assert_eq!(tagged, [SECRET], "{attributes:?}");
        }
    }

    /// A list or map leaves as the sender sent it unless a tag names a range of its text: one
    /// with no secret, and one whose only secret config ignores.
    #[tokio::test]
    async fn a_list_or_map_without_a_tagged_secret_leaves_as_it_came() {
        let ignored = SecretFingerprint::of(SECRET.as_bytes());
        let sanitizer = Sanitizer::new(Arc::new(Policy::local_on_host(&[], &[ignored])));
        let plain = json!({"kvlistValue": {"values": [
            {"key": "b", "value": {"arrayValue": {"values": [{"doubleValue": 1.0}, {}]}}},
            {"key": "a", "value": {"stringValue": "two\nlines"}},
        ]}});
        let mut request = log_request("test-harness", &[""]);
        let record = &mut request.resource_logs[0].scope_logs[0].log_records[0];
        record.body = Some(serde_json::from_value(plain).expect("an OTLP value"));
        record.attributes.push(nested_secret("arguments"));

        let sanitized = sanitizer.logs(request.clone()).await;

        assert_eq!(sanitized.request, request);
        assert_eq!(sanitized.values.suppressed.len(), 1);
    }

    /// The scan thread renders a value by recursion, and the decoder's own limit on nesting keeps
    /// that within the thread's stack.
    #[tokio::test]
    async fn the_deepest_value_a_request_can_hold_is_scanned() {
        let nested = |depth| {
            let mut request = log_request("test-harness", &[""]);
            request.resource_logs[0].scope_logs[0].log_records[0].body =
                Some((0..depth).fold(string_value(SECRET), |inner, _| list_of(inner)));
            ExportLogsServiceRequest::decode(request.encode_to_vec().as_slice()).ok()
        };
        let deepest = (0..200).map_while(nested).last().expect("a flat body");
        assert_eq!(nested(200), None);
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));

        let sanitized = sanitizer.logs(deepest).await;

        assert_eq!(sanitized.values.tagged.len(), 1);
    }

    #[tokio::test]
    async fn a_cancelled_scan_holds_up_the_next_until_its_work_ends() {
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
        let (started, on_start) = mpsc::channel();
        let (release, on_release) = mpsc::channel::<()>();
        let first = tokio::spawn({
            let sanitizer = sanitizer.clone();
            async move {
                sanitizer
                    .scan(move || {
                        started.send(()).expect("the test waits for the start");
                        // A failing test drops the sender, which ends the wait too.
                        let _ = on_release.recv();
                    })
                    .await;
            }
        });
        tokio::task::spawn_blocking(move || on_start.recv())
            .await
            .expect("the wait never panics")
            .expect("the first scan starts");
        first.abort();
        assert!(first.await.is_err_and(|error| error.is_cancelled()));

        let blocked = tokio::time::timeout(Duration::from_millis(300), sanitizer.scan(|| ())).await;
        assert!(
            blocked.is_err(),
            "a second scan ran while the cancelled first one still ran"
        );

        release.send(()).expect("the first scan still waits");
        tokio::time::timeout(Duration::from_secs(10), sanitizer.scan(|| ()))
            .await
            .expect("the second scan runs once the first one ends");
    }
    #[tokio::test]
    async fn a_scan_that_panics_leaves_the_thread_to_the_next() {
        let sanitizer = Sanitizer::new(Arc::new(Policy::local()));
        let first = tokio::spawn({
            let sanitizer = sanitizer.clone();
            async move { sanitizer.scan(|| panic!("a scan's bug")).await }
        });
        assert!(first.await.is_err_and(|error| error.is_panic()));

        assert_eq!(sanitizer.scan(|| 1).await, 1);
    }
}
