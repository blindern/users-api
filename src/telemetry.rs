use std::{env, sync::LazyLock, time::Instant};

use anyhow::Result;
use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, header::USER_AGENT},
    middleware::Next,
    response::Response,
};
use opentelemetry::{
    KeyValue, global, metrics::Histogram, propagation::Extractor, trace::TraceContextExt,
    trace::TracerProvider,
};
use opentelemetry_otlp::{MetricExporter, SpanExporter};
use opentelemetry_sdk::{
    metrics::SdkMeterProvider, propagation::TraceContextPropagator, trace::SdkTracerProvider,
};
use tracing::{Instrument, field::Empty, info, info_span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

pub struct Telemetry {
    tracer: SdkTracerProvider,
    meter: SdkMeterProvider,
}

/// Logs JSON to stdout. Exports traces and metrics when `OTEL_EXPORTER_OTLP_ENDPOINT` is set.
pub fn init() -> Result<Telemetry> {
    let mut tracer = SdkTracerProvider::builder();
    let mut meter = SdkMeterProvider::builder();
    if env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT").is_some() {
        tracer = tracer.with_batch_exporter(SpanExporter::builder().with_tonic().build()?);
        meter = meter.with_periodic_exporter(MetricExporter::builder().with_tonic().build()?);
    }
    let telemetry = Telemetry { tracer: tracer.build(), meter: meter.build() };

    global::set_text_map_propagator(TraceContextPropagator::new());
    global::set_meter_provider(telemetry.meter.clone());
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::registry()
        .with(filter)
        // The log collector reads `level` and `message` at the top level.
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .flatten_event(true)
                .with_current_span(false)
                .with_span_list(false),
        )
        .with(tracing_opentelemetry::layer().with_tracer(telemetry.tracer.tracer("users-api")))
        .init();
    Ok(telemetry)
}

impl Telemetry {
    /// Sends what is still buffered.
    pub fn shutdown(self) {
        let _ = self.tracer.shutdown();
        let _ = self.meter.shutdown();
    }
}

static DURATION: LazyLock<Histogram<f64>> = LazyLock::new(|| {
    global::meter("users-api")
        .f64_histogram("http.server.request.duration")
        .with_unit("s")
        .with_boundaries(vec![
            0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
        ])
        .build()
});

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.to_str().ok()
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

/// Logs, traces and measures each request.
pub async fn observe(request: Request, next: Next) -> Response {
    let start = Instant::now();
    let method = request.method().clone();
    let uri = request.uri().clone();
    let agent = request.headers().get(USER_AGENT).and_then(|value| value.to_str().ok());
    let agent = agent.unwrap_or("none").to_owned();
    let route = request.extensions().get::<MatchedPath>();
    let route = route.map_or("unmatched", MatchedPath::as_str).to_owned();

    let span = info_span!(
        "request",
        otel.name = format!("{method} {route}"),
        otel.kind = "server",
        otel.status_code = Empty,
        http.request.method = %method,
        http.route = route,
        http.response.status_code = Empty,
        url.path = uri.path(),
    );
    let parent = global::get_text_map_propagator(|p| p.extract(&Headers(request.headers())));
    let _ = span.set_parent(parent);
    let trace_id = span.context().span().span_context().trace_id();

    let response = next.run(request).instrument(span.clone()).await;

    let status = response.status();
    span.record("http.response.status_code", status.as_u16());
    if status.is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    DURATION.record(
        start.elapsed().as_secs_f64(),
        &[
            KeyValue::new("http.request.method", method.to_string()),
            KeyValue::new("http.route", route),
            KeyValue::new("http.response.status_code", i64::from(status.as_u16())),
        ],
    );
    info!(%trace_id, "[{status}] {method} {uri} (agent: {agent})");
    response
}
