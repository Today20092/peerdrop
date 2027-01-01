//! Instrument only the lab's CLI build. No event fields leave the process.
use std::io::Write;
use std::time::{Duration, Instant};

use peerdrop::ActivePath;
use tokio::sync::watch;
use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};

struct Clock(Instant);

#[derive(Default)]
struct Label(Option<&'static str>);

impl tracing::field::Visit for Label {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "reason" {
            self.0 = match format!("{value:?}").as_str() {
                "TimedOut" => Some("path::abandoned timeout"),
                "UnusableAfterNetworkChange" => Some("path::abandoned network_change"),
                raw if raw.starts_with("RemoteAbandoned") => Some("path::abandoned by_remote"),
                raw if raw.starts_with("ApplicationClosed") => Some("path::abandoned by_app"),
                _ => None,
            };
        }
        if field.name() == "message" {
            self.0 = match format!("{value:?}").as_str() {
                "connections are not good enough, triggering holepunching" => {
                    Some("periodic_check")
                }
                "no changes detected" => Some("monitor_unchanged"),
                "link change detected" => Some("network_changed"),
                "external network activity detected" => Some("monitor_rescan"),
                "remote addrs updated, triggering holepunching" => Some("remote_addresses"),
                "local addrs updated, triggering holepunching" => Some("local_addresses"),
                "triggering scheduled holepunching" => Some("scheduled"),
                _ => None,
            };
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for Clock {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let name = match event.metadata().target() {
            "iroh::_events::path::abandoned" => {
                let mut reason = Label::default();
                event.record(&mut reason);
                reason.0.unwrap_or("path::abandoned")
            }
            "iroh::_events::path::selected" => "path::selected",
            "iroh::_events::path::open" => "path::open",
            "iroh::_events::path::set_status" => "path::set_status",
            "iroh::_events::qnt::init" => "qnt::init",
            "trial::hint" => "network_change_request",
            _ => {
                let mut label = Label::default();
                event.record(&mut label);
                let Some(name) = label.0 else {
                    return;
                };
                name
            }
        };
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open("events")
            .expect("test events");
        writeln!(out, "iroh_ms={} {name}", self.0.elapsed().as_millis()).expect("event");
    }
}

pub fn start() {
    if std::env::var_os("LAB_CLOCK").is_some() {
        let selected = tracing_subscriber::filter::filter_fn(|meta| {
            matches!(
                meta.target(),
                "iroh::socket::remote_map::remote_state"
                    | "iroh::socket"
                    | "netwatch::netmon::actor"
                    | "trial::hint"
            ) || meta.target().starts_with("iroh::_events::path::")
                || meta.target() == "iroh::_events::qnt::init"
        });
        tracing_subscriber::registry()
            .with(Clock(Instant::now()).with_filter(selected))
            .init();
    }
}

pub fn hints(
    node: peerdrop::Node,
    network: &crate::network::Network,
) -> impl Fn(&ActivePath) + use<> {
    let (report, mut paths) = watch::channel(None);
    if std::env::var("LAB_CLOCK").as_deref() == Ok("hint")
        && !network.local
        && network.route == peerdrop::v2::RoutePolicy::PrivateOnly
    {
        tokio::spawn(async move {
            let mut was_direct = false;
            while paths.changed().await.is_ok() {
                match *paths.borrow_and_update() {
                    Some(true) => {
                        was_direct = true;
                        continue;
                    }
                    Some(false) if was_direct => was_direct = false,
                    _ => continue,
                }
                for seconds in [1, 2, 4, 8, 16] {
                    tokio::select! {
                        biased;
                        result = paths.changed() => {
                            if result.is_err() {return;}
                            was_direct = *paths.borrow_and_update() == Some(true);
                            break;
                        }
                        () = node.endpoint().closed() => return,
                        () = tokio::time::sleep(Duration::from_secs(seconds)) => {}
                    }
                    tracing::debug!(target: "trial::hint", "hint");
                    node.endpoint().network_change().await;
                }
            }
        });
    }
    move |path| {
        let now = match path {
            ActivePath::Direct(_) => true,
            ActivePath::Relay(_) => false,
            _ => return,
        };
        let _ = report.send(Some(now));
    }
}
