//! Disposable test subscriber. Emit only fixed words and process-local connection numbers.
use peerdrop::observe::{emit, label};
use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Default)]
struct Reason {
    id: usize,
    why: &'static str,
}

impl tracing::field::Visit for Reason {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "conn_id" {
            if let Ok(n) = format!("{value:?}").parse() {
                self.id = label(n);
            }
        }
        if field.name() == "reason" {
            self.why = match format!("{value:?}").as_str() {
                "TimedOut" => "timeout",
                "UnusableAfterNetworkChange" => "network_change",
                raw if raw.starts_with("RemoteAbandoned") => "by_remote",
                raw if raw.starts_with("ApplicationClosed") => "by_app",
                _ => "other",
            }
        }
    }
}

struct Clock;
impl<S: tracing::Subscriber> Layer<S> for Clock {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut r = Reason::default();
        event.record(&mut r);
        match event.metadata().target() {
            "iroh::_events::path::abandoned" => {
                emit(&format!("conn={} path::abandoned {}", r.id, r.why))
            }
            "iroh::_events::conn::closed" => emit(&format!("conn={} closed", r.id)),
            "iroh::_events::qnt::init" => emit("qnt::init"),
            _ => {}
        }
    }
}

pub fn start() {
    if std::env::var_os("LAB_CLOCK").is_some() {
        emit("started");
        let selected = tracing_subscriber::filter::filter_fn(|meta| {
            matches!(
                meta.target(),
                "iroh::_events::path::abandoned"
                    | "iroh::_events::conn::closed"
                    | "iroh::_events::qnt::init"
            )
        });
        tracing_subscriber::registry()
            .with(Clock.with_filter(selected))
            .init();
    }
}
