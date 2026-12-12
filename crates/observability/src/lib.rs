use http::{HeaderMap, HeaderName, HeaderValue};
use opentelemetry::{Context, global, propagation::Injector};
use reqwest::RequestBuilder;
use tracing_opentelemetry::OpenTelemetrySpanExt;

pub fn mark_span_as_error(span: &tracing::Span, error_type: &str) {
    span.record("otel.status_code", "ERROR");
    span.record("error.type", error_type);
}

pub fn with_current_trace_context(builder: RequestBuilder) -> RequestBuilder {
    with_trace_context(builder, &tracing::Span::current().context())
}

pub fn with_trace_context(mut builder: RequestBuilder, context: &Context) -> RequestBuilder {
    let mut carrier = TraceHeaderCarrier::default();
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(context, &mut carrier);
    });

    for (key, value) in carrier.0 {
        builder = builder.header(key, value);
    }

    builder
}

pub fn inject_trace_context(headers: &mut HeaderMap, context: &Context) {
    global::get_text_map_propagator(|propagator| {
        propagator.inject_context(context, &mut HeaderMapInjector(headers));
    });
}

#[derive(Default)]
struct TraceHeaderCarrier(Vec<(String, String)>);

impl Injector for TraceHeaderCarrier {
    fn set(&mut self, key: &str, value: String) {
        self.0.push((key.to_string(), value));
    }
}

struct HeaderMapInjector<'a>(&'a mut HeaderMap);

impl Injector for HeaderMapInjector<'_> {
    fn set(&mut self, key: &str, value: String) {
        let Ok(name) = HeaderName::from_bytes(key.as_bytes()) else {
            return;
        };
        let Ok(value) = HeaderValue::from_str(&value) else {
            return;
        };
        self.0.insert(name, value);
    }
}
