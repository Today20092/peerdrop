//! Test-only adapter for the production library used by the command.
//! Input is one public kit vector on stdin. Never pass a user's real link.
use peerdrop::link::Mode;
use peerdrop::token::{Operation, Secret};
use peerdrop::v2::{
    self, Direct, Direction, Hello, Manifest, PathKind, Proof, RoutePolicy, Services,
};
use serde_json::{Value, json};

pub(crate) fn answer(kind: &str, v: &Value) -> Option<Value> {
    let text = |k: &str| v[k].as_str();
    let policy = |k: &str| {
        serde_json::from_value::<RoutePolicy>(v[k].clone())
            .ok()
            .map(RoutePolicy::permissions)
    };
    Some(match kind {
        "link" | "link_hints" => {
            let mut link = v2::link::parse(text("link")?).ok()?;
            if kind == "link_hints" {
                link = v2::link::allowed(&link, policy("policy")?);
            }
            let addrs: Vec<_> = link.addrs.iter().map(ToString::to_string).collect();
            let mut result = json!({"relays":link.relays,"addrs":addrs,"hosts":link.hosts});
            if kind == "link" {
                result["peer"] = json!(link.peer);
                result["mode"] = json!(if link.mode == Mode::Pull {
                    "pull"
                } else {
                    "push"
                });
                result["token"] = json!(link.token.as_ref().map(Secret::expose));
            }
            result
        }
        "fingerprint" => json!({"fingerprint":v2::fingerprint(&text("peer_id")?.parse().ok()?)}),
        "labels" => {
            let mut hello = Hello::ours(None);
            let label = |key: &str| v["sent"][key].as_str().map(str::to_owned);
            hello.app = label("app");
            hello.app_version = label("app_version");
            hello.device_name = label("device_name");
            hello.device_kind = label("device_kind");
            json!(hello.labels())
        }
        "snapshot" => {
            let items: Vec<v2::Item> = serde_json::from_value(v["items"].clone()).ok()?;
            json!({"snapshot_blake3":Manifest::of(&items, 1).snapshot_blake3})
        }
        "token" => json!({"token_id":v2::token_id(&Secret::parse(text("token")?).ok()?)}),
        "proof" => {
            let proof = Proof {
                challenge: text("challenge")?,
                issuer: text("issuer")?,
                holder: text("holder")?,
                direction: match text("direction")? {
                    "initiator_to_acceptor" => Direction::InitiatorToAcceptor,
                    "acceptor_to_initiator" => Direction::AcceptorToInitiator,
                    _ => return None,
                },
                operation: match text("operation")? {
                    "offer" => Operation::Offer,
                    "fetch" => Operation::Fetch,
                    "x-pair" => Operation::Pair,
                    _ => return None,
                },
                stream: v["stream_id"].as_u64()?,
                transfer_id: text("transfer_id")?,
            };
            json!({"mac":proof.auth(&Secret::parse(text("token")?).ok()?)?.mac})
        }
        "route" => {
            let r = policy("one")?.and(policy("other")?);
            let services = |s| match s {
                Services::None => json!([]),
                Services::Private => json!(["private"]),
                Services::All => json!(["public", "private"]),
            };
            let on = |allowed: &dyn Fn(PathKind) -> bool| {
                json!({
                    "lan_direct":allowed(PathKind::LanDirect), "other_direct":allowed(PathKind::OtherDirect),
                    "private_relay":allowed(PathKind::PrivateRelay), "public_relay":allowed(PathKind::PublicRelay),
                })
            };
            json!({"permissions":{
                "public_lookup":services(r.public_lookup),"signaling_relay":services(r.signaling_relay),
                "direct_paths":if r.direct_paths == Direct::Lan {"lan"} else {"any"},
                "payload_relay":services(r.payload_relay)},
                "control_on":on(&|p| r.control_on(p)), "payload_on":on(&|p| r.payload_on(p))})
        }
        #[cfg(not(target_family = "wasm"))]
        "preview" => {
            let mut bytes = data_encoding::HEXLOWER
                .decode(text("hex")?.as_bytes())
                .ok()?;
            if let Some(len) = v["pad_to"].as_u64() {
                bytes.resize(usize::try_from(len).ok()?, 0);
            }
            match v2::preview::check(&bytes) {
                Ok(picture) => json!(picture),
                Err(reason) => json!({"reason": reason}),
            }
        }
        // §11.4, an item with what the experiments add.
        "metadata_item" => {
            let offer = json!({"type": "offer", "transfer_id": "t", "items": [v["item"]]});
            let read = v2::Message::parse(offer.to_string().as_bytes());
            json!({"valid": read.is_ok()})
        }
        // §11.10, the button for a saved text.
        "text_intent" => {
            let item = serde_json::from_value::<v2::Item>(v["item"].clone()).ok()?;
            let mut saved = data_encoding::HEXLOWER
                .decode(text("hex")?.as_bytes())
                .ok()?;
            if let Some(len) = v["fill_to"].as_u64() {
                saved.resize(usize::try_from(len).ok()?, b'x');
            }
            let mut offered = peerdrop::wire::Item::from(&item);
            offered.text_intent = item.text_intent;
            json!({"action": offered.text_action(&saved)})
        }
        // §11.8, the list of volunteer relays.
        "relay_entry" => {
            let entry = serde_json::from_value::<v2::relays::Entry>(v["entry"].clone()).ok();
            match entry.and_then(|entry| entry.read(v["now"].as_u64()?).ok()) {
                Some(body) => json!({
                    "valid": true, "key": body.key, "url": body.url,
                    "signed": body.signed, "expires": body.expires,
                }),
                None => json!({"valid": false}),
            }
        }
        "relay_merge" => {
            let copies = v["copies"].as_array()?.iter().filter_map(Value::as_array);
            let entries = copies.flatten().cloned();
            let entries = entries.filter_map(|entry| serde_json::from_value(entry).ok());
            json!({"entries": v2::relays::merge(entries, v["now"].as_u64()?)})
        }
        "relay_copy" => match v2::relays::copy_entries(text("text")?.as_bytes()) {
            Ok(entries) => json!({"entries": v2::relays::merge(entries, v["now"].as_u64()?).len()}),
            Err(_) => json!({"refused": true}),
        },
        // §11.11
        "hold_frame" => {
            json!({"valid": v2::Message::parse(v["message"].to_string().as_bytes()).is_ok()})
        }
        "hold_proof" => {
            let evidence: v2::hold::seal::Evidence =
                serde_json::from_value(v["evidence"].clone()).ok()?;
            let reserved = serde_json::from_value(v["reservation"].clone()).ok()?;
            let digest = data_encoding::HEXLOWER
                .decode(text("digest")?.as_bytes())
                .ok()?
                .try_into()
                .ok()?;
            let valid = evidence
                .check(
                    text("recipient")?,
                    text("sender")?,
                    &reserved,
                    v["size"].as_u64()?,
                    &digest,
                )
                .is_ok();
            json!({"valid":valid})
        }
        "hold_permission" => match permission(v) {
            Some(read) => json!({"valid": true, "permission": read}),
            None => json!({"valid": false}),
        },
        "hold_placement" => {
            let asked = &v["placement"];
            json!({"allows": permission(v)?.allows(&v2::hold::Placement {
                sender: asked["sender"].as_str()?,
                holder: asked["holder"].as_str()?,
                sealed_bytes: asked["sealed_bytes"].as_u64()?,
                now_ms: asked["now_ms"].as_u64()?,
            })})
        }
        "hold_result" => {
            let held = v2::hold::Held {
                hold_id: v["held"]["hold_id"].as_str()?,
                recipient: v["held"]["recipient"].as_str()?,
                sender: v["held"]["sender"].as_str()?,
                sealed_blake3: v["held"]["sealed_blake3"].as_str()?,
            };
            let outcome = statement(v).and_then(|s| v2::hold::Outcome::read(&s, &held).ok());
            json!({"outcome": outcome})
        }
        "hold_conversation" => {
            let (from, me) = (v["recipient"].as_str()?, v["sender"].as_str()?);
            let (mut taken, mut now) = (v2::hold::Taken::default(), 0);
            let mut replies = Vec::new();
            for step in v["steps"].as_array()? {
                now = step["now_ms"].as_u64()?;
                let asked = v2::Message::parse(step["message"].to_string().as_bytes());
                let reply = match &asked {
                    Ok(v2::Message::Hold(asked)) => taken.answer(asked, me, from, now).ok(),
                    _ => None,
                };
                replies.push(match reply {
                    Some(reply) => json!(reply.map(|reply| v2::Message::Hold(Box::new(reply)))),
                    None => json!("malformed"),
                });
            }
            let usable = taken.usable(from, now).into_iter();
            let usable: Vec<_> = usable.map(|(_, p)| p.permission_id).collect();
            json!({"replies": replies, "usable": usable})
        }
        "hold_room" => json!({"replies": hold_room(v)?}),
        #[cfg(not(target_family = "wasm"))]
        "hold_upload" => json!({"replies": hold_upload(v)?}),
        // A browser keeps nothing that a holder could bring.
        #[cfg(not(target_family = "wasm"))]
        "hold_pickup" => {
            let runtime = tokio::runtime::Builder::new_current_thread().build();
            json!({"replies": runtime.ok()?.block_on(hold_pickup(v))?})
        }
        _ => return None,
    })
}

/// The replies of a recipient that has nothing yet.
#[cfg(not(target_family = "wasm"))]
async fn hold_pickup(v: &Value) -> Option<Vec<Value>> {
    use peerdrop::state::{Memory, State};
    use v2::hold::HoldAnswer;
    let seed = data_encoding::HEXLOWER.decode(v["seed"].as_str()?.as_bytes());
    let key = iroh::SecretKey::from_bytes(&seed.ok()?.try_into().ok()?);
    let me = key.public().to_string();
    let state = std::sync::Arc::new(State::new(Memory::default()));
    for (name, blocked) in [("known", false), ("blocked", true)] {
        for id in v[name].as_array()? {
            let id = id.as_str()?;
            let link = peerdrop::link::Link::new(id.to_owned(), Mode::Push);
            state.import_paired(link, id, 1).ok()?;
            if blocked {
                state.unpair(id).ok()?;
            }
        }
    }
    let steps = v["steps"].as_array()?;
    for live in v["live"].as_array()? {
        let live = serde_json::from_value(live.clone()).ok()?;
        let start = steps.first()?["now_ms"].as_u64()?;
        // No step opens an envelope, so any private key does.
        state.give_as_vector(&me, &live, [17; 32], start).ok()?;
    }
    let mut replies = Vec::new();
    for step in steps {
        let (from, now) = (step["from"].as_str()?, step["now_ms"].as_u64()?);
        let asked = v2::Message::parse(step["message"].to_string().as_bytes());
        let reply = match &asked {
            Ok(v2::Message::Hold(asked)) => {
                let auto = v["auto"].as_bool()?;
                let reply = state.answer_pickup_at(&key, auto, asked, from, now);
                match reply.await.ok() {
                    // With nothing of its own, it answers as a holder.
                    Some(None) if asked.op == "status" => {
                        let app = (HoldAnswer::Denied, None);
                        state
                            .answer_hold_at(asked, &me, (from, None), app, now)
                            .ok()
                    }
                    reply => reply,
                }
            }
            _ => None,
        };
        replies.push(match reply {
            Some(reply) => json!(reply.map(|reply| v2::Message::Hold(Box::new(reply)))),
            None => json!("malformed"),
        });
    }
    Some(replies)
}

/// The replies of a holder, whose person knows one sender.
fn hold_room(v: &Value) -> Option<Vec<Value>> {
    use peerdrop::state::{Memory, State};
    let state = State::new(Memory::default());
    open_room(&state, v)?;
    let steps = v["steps"].as_array()?.iter();
    steps.map(|step| hold_reply(&state, v, step)).collect()
}

fn open_room(state: &peerdrop::state::State, v: &Value) -> Option<()> {
    let known = peerdrop::link::Link::new(v["known"].as_str()?.to_owned(), Mode::Push);
    state.import_paired(known, "a phone", 1).ok()?;
    let totals = &v["totals"];
    let room = totals["bytes"]
        .as_u64()
        .map(|max_bytes| v2::hold::HoldRoom {
            max_bytes,
            max_placements: totals["placements"].as_u64().unwrap_or(0) as usize,
            strangers_max_bytes: totals["strangers_bytes"].as_u64(),
            strangers: serde_json::from_value(totals["strangers"].clone()).unwrap_or_default(),
        });
    state.open_hold_room(room).ok()
}

fn hold_reply(state: &peerdrop::state::State, v: &Value, step: &Value) -> Option<Value> {
    use v2::hold::HoldAnswer;
    let app = &step["app"];
    let answer = match app["word"].as_str()? {
        "yes" => HoldAnswer::Allow {
            expires_at_ms: app["expires_at_ms"].as_u64(),
        },
        "full" => HoldAnswer::Full,
        _ => HoldAnswer::Denied,
    };
    let (me, from) = (v["holder"].as_str()?, step["from"].as_str()?);
    let decided = (answer, step["free"].as_u64());
    let now = step["now_ms"].as_u64()?;
    let address = step["address"].as_str().and_then(|ip| ip.parse().ok());
    let asked = v2::Message::parse(step["message"].to_string().as_bytes());
    let reply = match &asked {
        Ok(v2::Message::Hold(asked)) => state
            .answer_hold_at(asked, me, (from, address), decided, now)
            .ok(),
        _ => None,
    };
    Some(match reply {
        Some(reply) => json!(reply.map(|reply| v2::Message::Hold(Box::new(reply)))),
        None => json!("malformed"),
    })
}

/// The replies of a holder that starts again before each step, with what is on disk.
#[cfg(not(target_family = "wasm"))]
fn hold_upload(v: &Value) -> Option<Vec<Value>> {
    use peerdrop::state::{Files, State};
    let home = tempfile::tempdir().ok()?;
    let start = || {
        Some(std::sync::Arc::new(State::new(
            Files::open(home.path()).ok()?,
        )))
    };
    open_room(&*start()?, v)?;
    let sealed = data_encoding::HEXLOWER.decode(v["sealed_hex"].as_str()?.as_bytes());
    let sealed = sealed.ok()?;
    let (mut replies, mut reserved) = (Vec::new(), std::collections::HashMap::new());
    for step in v["steps"].as_array()? {
        let (state, from, upload) = (start()?, step["from"].as_str()?, &step["upload"]);
        if upload.is_null() {
            let reply = hold_reply(&state, v, step)?;
            let asked = &step["message"];
            if asked["op"] == "reserve"
                && (reply["state"] == "reserved" || reply["state"] == "partial")
            {
                reserved.insert((from, asked["hold_id"].as_str()?), asked);
            }
            replies.push(reply);
            continue;
        }
        let offer = v2::Message::parse(upload["offer"].to_string().as_bytes());
        let Ok(v2::Message::Offer(offer)) = offer else {
            return None;
        };
        let until = upload["until"].as_u64()? as usize;
        let inverted = upload["inverted"].as_bool()?;
        let arrive = |at: u64| {
            let bytes = sealed[at as usize..until].iter();
            bytes.map(|b| if inverted { !b } else { *b }).collect()
        };
        let reservation = reserved.get(&(from, upload["offer"]["x-peerdrop-hold"].as_str()?));
        let kept = match reservation {
            None => None,
            Some(asked) => {
                let asked = v2::Message::parse(asked.to_string().as_bytes());
                let Ok(v2::Message::Hold(asked)) = asked else {
                    return None;
                };
                let (me, free) = (v["holder"].as_str()?, step["free"].as_u64());
                let now = step["now_ms"].as_u64()?;
                let kept = state.upload_hold_at(&offer, &asked, (me, from), free, arrive, now);
                kept.ok()?
            }
        };
        replies.push(match kept {
            Some((at, kept)) => json!({"accepted_from": at, "kept": kept}),
            None => json!({"declined": true}),
        });
    }
    Some(replies)
}

fn statement(v: &Value) -> Option<v2::hold::Statement> {
    serde_json::from_value(v["statement"].clone()).ok()
}

fn permission(v: &Value) -> Option<v2::hold::Permission> {
    v2::hold::Permission::read(&statement(v)?, v["recipient"].as_str()?).ok()
}

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let request: Value = serde_json::from_reader(std::io::stdin().lock())?;
    let kind = request["kind"].as_str().ok_or("missing kind")?;
    let output = answer(kind, &request["input"]).unwrap_or_else(|| json!({"invalid":true}));
    serde_json::to_writer(std::io::stdout().lock(), &output)?;
    Ok(())
}
