//! Model tests for pairing (v2 §11.2-§11.3).
//! The rules are in docs/agents/pairing-model-rules.md.

use proptest::prelude::*;
use proptest::test_runner::{RngSeed, TestRunner};

use super::*;

const NAMES: [&str; 3] = ["Desk", "Laptop", "Phone"];
const GUESSES: usize = 3;
/// Who starts and with whom: mostly the two others with the first, so that
/// things meet.
const PAIRS: [(usize, usize); 7] = [(1, 0), (1, 0), (1, 0), (2, 0), (2, 0), (0, 1), (2, 1)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    PairQr,
    PairCode,
    WrongCode,
    OpenCode,
    CloseCodes,
    Expire,
    Close,
    Offer,
    Fetch,
    Probe,
    Token,
    Unpair,
    NewKey,
    Restart,
}

const WEIGHTS: [(u32, Op); 14] = [
    (8, Op::PairQr),
    (8, Op::PairCode),
    (5, Op::WrongCode),
    (2, Op::OpenCode),
    (1, Op::CloseCodes),
    (2, Op::Expire),
    (1, Op::Close),
    (5, Op::Offer),
    (4, Op::Fetch),
    (4, Op::Probe),
    (2, Op::Token),
    (4, Op::Unpair),
    (3, Op::NewKey),
    (2, Op::Restart),
];

/// What the two people do in one pairing: `ours` started it.
#[derive(Clone, Copy, Debug)]
struct People {
    ours: &'static str,
    theirs: &'static str,
    our_label: Option<&'static str>,
    their_label: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
struct Pick {
    op: Op,
    pair: (usize, usize),
    people: People,
    /// Whether the other device is ready for it, as its person would make it.
    opens: bool,
    older: bool,
    /// For an offer or a fetch: who unpairs the other just before the yes.
    unpairs: Option<By>,
    /// Another process does what its person wants, and hears the guesses: a
    /// command beside the app, on the same store.
    there: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Starter,
    Other,
}

/// A code that a device made, and what is left of it.
struct Shown {
    code: Code,
    guesses: usize,
    over: bool,
}

/// What one device must know, and what it must have stored.
struct Known {
    device: Device,
    opened: Option<PairBy>,
    shown: Vec<Shown>,
    /// By code, as this device typed it.
    tried: HashMap<String, usize>,
    /// The label of each peer.
    trusts: BTreeMap<String, String>,
    /// Unpaired, or replaced.
    out: BTreeSet<String>,
    there: bool,
}

type R = Result<(), String>;

impl Known {
    async fn new(name: &str) -> Self {
        let device = Device::new(name).await;
        device.person.shares();
        Self {
            device,
            opened: None,
            shown: Vec::new(),
            tried: HashMap::new(),
            trusts: BTreeMap::new(),
            out: BTreeSet::new(),
            there: false,
        }
    }

    /// The store, in the process that does this step. A command opens it anew.
    fn by_person(&self) -> Arc<State> {
        let person = &self.device.person;
        match self.there {
            true => Arc::new(State::new(
                Files::open(person.home.path().join("state")).unwrap(),
            )),
            false => person.state.clone(),
        }
    }

    fn id(&self) -> String {
        self.device.node.id()
    }

    fn name(&self) -> &str {
        &self.device.person.name
    }

    /// Forgets `id`, as its device must.
    fn unpaired(&mut self, id: &str) -> bool {
        let was = self.trusts.remove(id).is_some();
        if was {
            self.out.insert(id.to_owned());
        }
        was
    }

    fn open(&mut self, by: Option<PairBy>) {
        self.opened = by;
        *self.device.person.pairing.lock().unwrap() = by;
    }

    fn open_code(&mut self) {
        let code = self.device.open_code();
        self.shown.push(Shown {
            code,
            guesses: 0,
            over: false,
        });
        self.open(Some(PairBy::Code));
    }

    /// The other paired peer that has this label.
    fn named(&self, label: &str, id: &str) -> Option<String> {
        let same = |has: &str| has.to_lowercase() == label.to_lowercase();
        let mut all = self.trusts.iter();
        all.find(|(peer, has)| same(has) && *peer != id)
            .map(|(peer, _)| peer.clone())
    }

    fn label(&self, id: &str, name: &str, given: Option<&str>) -> String {
        let known = self.trusts.get(id).cloned();
        given.map(str::to_owned).or(known).unwrap_or(name.into())
    }

    /// Whether it may store `id` now that its person said yes, and stores it.
    fn pinned(
        &mut self,
        id: &str,
        name: &str,
        given: Option<&str>,
        replaces: Option<&str>,
    ) -> bool {
        let label = self.label(id, name, given);
        if let Some(other) = self.named(&label, id) {
            if replaces != Some(&other) {
                return false;
            }
            self.trusts.remove(&other);
            self.out.insert(other);
        }
        self.trusts.insert(id.to_owned(), label);
        self.out.remove(id);
        true
    }

    /// What it keeps of its newest code, once that is made. A try of a code that
    /// `Op::Expire` ended clears its password, so nothing more comes of that one.
    async fn kept_code(&self) -> Option<(std::path::PathBuf, Value)> {
        self.kept_slot(self.shown.last()?.code.slot()).await
    }

    async fn kept_slot(&self, slot: u16) -> Option<(std::path::PathBuf, Value)> {
        let file = self.device.person.home.path().join("state");
        let file = std::fs::read_dir(file).unwrap().flatten().find(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.split('.').next() == Some(&format!("code-{slot}"))
        })?;
        for _ in 0..500 {
            let record = std::fs::read(file.path()).unwrap_or_default();
            if let Ok(record) = serde_json::from_slice::<Value>(&record)
                && (record["password"].is_string()
                    || record["redeemed"] == true
                    || record["expires_ms"] == 1
                    || record["guesses"].as_u64() >= Some(3))
            {
                return Some((file.path(), record));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the code was never made");
    }

    async fn stop(&mut self) {
        self.device.task.abort();
        let _ = (&mut self.device.task).await;
        self.device.person.sessions.lock().unwrap().clear();
        self.device.node.close().await;
    }
}

/// Counts a try of `code` on both sides. Why it must fail, if it must.
fn met(one: &mut Known, to: &mut Known, code: &Code) -> Option<&'static str> {
    let tried = one.tried.entry(code.expose().to_owned()).or_default();
    if *tried >= GUESSES {
        return Some("tried enough");
    }
    *tried += 1;
    let mut newest = to.shown.iter_mut().rev();
    let shown = newest.find(|shown| shown.code.slot() == code.slot());
    let Some(shown) = shown.filter(|shown| !shown.over && shown.guesses < GUESSES) else {
        return Some("Unauthorized");
    };
    shown.guesses += 1;
    if shown.code.expose() != code.expose() {
        return Some("Unauthorized");
    }
    shown.over = true;
    *tried = GUESSES;
    None
}

/// The same slot with another first word: the `n`th of two.
fn wrong(code: &Code, n: usize) -> Code {
    let mut parts: Vec<_> = code.expose().split('-').collect();
    let others = ["abandon", "ability", "able"];
    let mut others = others.into_iter().filter(|word| *word != parts[1]);
    let other = others.nth(n).unwrap();
    parts[1] = other;
    Code::parse(&parts.join("-")).unwrap()
}

/// A person who says yes under `label`, and to replace the device `other`.
fn yes(label: Option<&str>, replace: Option<String>) -> PairAs {
    PairAs {
        label: label.map(str::to_owned),
        replace,
    }
}

/// How a pairing or an offer ended, in the words of the model.
fn ending<T>(result: Result<T, Error>, good: &str) -> String {
    match result {
        Ok(_) => good.into(),
        Err(Error::Declined(reason)) => format!("{reason:?}"),
        Err(Error::KeyChanged(_)) => "key changed".into(),
        Err(Error::Invalid(_)) => "tried enough".into(),
        Err(Error::Unsupported(_)) => "unsupported".into(),
        Err(error) => format!("{error:?}"),
    }
}

impl Person {
    /// Shares a text from memory with everyone it did not unpair.
    fn shares(&self) {
        *self.share.lock().unwrap() = vec![v2::from_text("shared")];
        self.shares_openly.store(true, Ordering::Relaxed);
    }
}

struct Model {
    known: Vec<Known>,
    trace: Vec<String>,
}

impl Model {
    async fn new() -> Self {
        let mut known = Vec::new();
        for name in NAMES {
            known.push(Known::new(name).await);
        }
        Self {
            known,
            trace: Vec::new(),
        }
    }

    fn fail(&self, rule: &str, message: &str) -> String {
        format!("{rule}: {message}; steps={:?}", self.trace)
    }

    fn lost(&self, error: &Error) -> String {
        self.fail("both-say-yes", &format!("no connection: {error:?}"))
    }

    fn both(&mut self, (one, to): (usize, usize)) -> (&mut Known, &mut Known) {
        let [one, to] = self.known.get_disjoint_mut([one, to]).unwrap();
        (one, to)
    }

    fn check_stores(&self) -> R {
        for known in &self.known {
            let stored = known.device.state().peers().unwrap();
            let (paired, out): (Vec<_>, Vec<_>) =
                stored.into_iter().partition(|p| p.trust == Trust::Paired);
            let trusts: BTreeMap<_, _> = paired.into_iter().map(|p| (p.peer, p.label)).collect();
            if trusts != known.trusts {
                let (got, want) = (trusts.values(), known.trusts.values());
                let what = format!("{} trusts {got:?}, not {want:?}", known.name());
                return Err(self.fail("both-say-yes", &what));
            }
            if out.into_iter().map(|p| p.peer).collect::<BTreeSet<_>>() != known.out {
                let what = format!("{} forgot whom it unpaired", known.name());
                return Err(self.fail("unpaired-stays-out", &what));
            }
        }
        Ok(())
    }

    /// One pairing. It must end as the model says, and ask whom it says.
    async fn pair(&mut self, pair: (usize, usize), code: Option<Code>, people: People) -> R {
        let (one, to) = self.both(pair);
        let (me, them) = (one.id(), to.id());
        let (my_name, their_name) = (one.name().to_owned(), to.name().to_owned());
        let label = one.label(&them, &their_name, people.our_label);
        let ours = one
            .named(&label, &them)
            .filter(|_| people.ours == "replace");
        let warned = to.named(&my_name, &me);
        // Only the one that the question named.
        let theirs = warned.clone().filter(|_| people.theirs == "replace");

        // What must happen, in this order.
        let (mut rule, mut reaches) = ("both-say-yes", false);
        let failed = |one, to| code.as_ref().and_then(|code| met(one, to, code));
        let end = if to.opened.is_none() {
            rule = "code-opens-once";
            "unsupported"
        } else if let Some(failed) = failed(one, to) {
            rule = "code-opens-once";
            failed
        } else if people.ours == "no" {
            "UserDeclined"
        } else if code.is_none() && to.opened == Some(PairBy::Code) {
            rule = "code-opens-once";
            "Unauthorized"
        } else {
            reaches = true;
            if people.theirs == "no" {
                "UserDeclined"
            } else if people.theirs == "waits" {
                "hung up"
            } else if !to.pinned(&me, &my_name, people.their_label, theirs.as_deref()) {
                rule = "one-name-one-key";
                "Unauthorized"
            } else if !one.pinned(&them, &their_name, people.our_label, ours.as_deref()) {
                rule = "one-name-one-key";
                "key changed"
            } else {
                "paired"
            }
        };

        let answer = Answer {
            says: people.theirs.into(),
            label: people.their_label.map(str::to_owned),
            replace: None,
        };
        let host = to.device.person.clone();
        host.answers.lock().unwrap().insert(me, answer);
        let asked = || host.requests.lock().unwrap().len();
        let before = asked();
        let link = to.device.link().await;
        let (node, state) = (one.device.node.clone(), one.device.state().clone());
        let (profile, how) = (one.device.person.profile(), yes(people.our_label, ours));
        let (by_code, says_no) = (code.is_some(), people.ours == "no");
        let mut pairing = tokio::spawn(async move {
            let pairing = match node.pair(&link, SOON, &state, code.as_ref()).await {
                Ok(pairing) => pairing,
                Err(error) => return (None, ending(Err::<(), _>(error), "")),
            };
            let number = pairing.number().map(str::to_owned);
            if says_no {
                pairing.decline().await;
                return (number, "UserDeclined".into());
            }
            let ended = pairing.confirm(&state, &profile, how).await;
            (number, ending(ended, "paired"))
        });
        let mut number = None;
        let got = if end == "hung up" {
            let waits = async {
                while asked() == before {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            };
            tokio::select! {
                done = &mut pairing => done.unwrap().1,
                () = waits => {
                    pairing.abort();
                    let _ = pairing.await;
                    end.into()
                }
            }
        } else {
            let done = pairing.await.unwrap();
            number = done.0;
            done.1
        };
        if got != end {
            let what = format!("a pairing ended with {got}, not {end}");
            return Err(self.fail(rule, &what));
        }
        let requests = host.requests.lock().unwrap();
        if requests.len() - before != usize::from(reaches) {
            let what = format!("{} questions", requests.len() - before);
            return Err(self.fail("both-say-yes", &what));
        }
        if let Some(request) = requests.last().filter(|_| reaches) {
            if request.key_changed.as_ref().map(|p| &p.peer) != warned.as_ref() {
                let what = "the question does not name the device that has this name";
                return Err(self.fail("one-name-one-key", what));
            }
            let same = end == "hung up" || request.number == number;
            if !same || request.number.is_some() != by_code {
                let what = "the two people see different numbers";
                return Err(self.fail("both-say-yes", what));
            }
        }
        Ok(())
    }

    /// Wrong guesses at the same moment, in this process and in another one on
    /// the same store. Together they have the guesses of one.
    async fn two_guesses(&mut self, pair: (usize, usize), codes: Vec<Code>) -> R {
        let (one, to) = self.both(pair);
        let slot = codes[0].slot();
        // Only the process that made the code can wait for its background write.
        to.kept_slot(slot).await;
        let (name, home) = (to.name().to_owned(), to.device.person.home.clone());
        // It waits between the look at the count and the write.
        let slow = Arc::new(Mutex::new(Some(("code-", Duration::from_millis(50)))));
        let at = home.path().join("state");
        let (state, ..) = common::mortal_state_in(&at, None, Arc::default(), slow);
        let options = NodeOptions {
            key: Some(fresh_key()),
            ..NodeOptions::default()
        };
        let other = Device::start_on(state, &name, home, options).await;
        *other.person.pairing.lock().unwrap() = Some(PairBy::Code);
        to.open(Some(PairBy::Code));
        let links = [to.device.link().await, other.link().await];
        let guesses = codes.into_iter().enumerate().map(|(n, code)| {
            let owed = met(one, to, &code).unwrap();
            let (node, state) = (one.device.node.clone(), one.device.state().clone());
            let link = links[n % 2].clone();
            tokio::spawn(async move {
                let got = node.pair(&link, SOON, &state, Some(&code)).await;
                (ending(got.map(|_| ()), "paired"), owed)
            })
        });
        // Two of them are the same code, and either may be the one too many.
        let (mut got, mut owed) = (Vec::new(), Vec::new());
        for guess in join_all(guesses.collect::<Vec<_>>()).await {
            let (one, other) = guess.unwrap();
            got.push(one);
            owed.push(other);
        }
        got.sort();
        owed.sort_unstable();
        if got != owed {
            let what = format!("guesses beside another process ended with {got:?}, not {owed:?}");
            return Err(self.fail("code-opens-once", &what));
        }
        other.task.abort();
        other.node.close().await;
        let (_, to) = self.both(pair);
        let shown = to
            .shown
            .iter()
            .rev()
            .find(|s| s.code.slot() == slot)
            .unwrap();
        if !shown.over {
            let Some((_, record)) = to.kept_slot(slot).await else {
                return Err(self.fail("code-opens-once", "the guessed code disappeared"));
            };
            let guesses = shown.guesses;
            if record["guesses"] != guesses {
                let what = format!("{} guesses are counted, not {guesses}", record["guesses"]);
                return Err(self.fail("code-opens-once", &what));
            }
        }
        Ok(())
    }

    /// What happens before the yes, and whether it ends the transfer.
    fn unpairs(&mut self, pair: (usize, usize), by: By) -> (Box<dyn FnOnce() + Send>, bool) {
        let (one, to) = self.both(pair);
        let (at, whom) = match by {
            By::Starter => (one, to),
            By::Other => (to, one),
        };
        let (state, id) = (at.by_person(), whom.id());
        let was = at.unpaired(&id);
        let unpair = move || assert_eq!(state.unpair(&id).unwrap(), was);
        (Box::new(unpair), was)
    }

    /// `one` takes the text that `to` shares with everyone it did not unpair.
    async fn fetch(&mut self, pair: (usize, usize), yes: bool, unpairs: Option<By>) -> R {
        let (one, to) = self.both(pair);
        let may = !to.out.contains(&one.id());
        let link = to.device.node.link(Mode::Pull, None).await;
        let (node, state) = (one.device.node.clone(), one.device.state().clone());
        let profile = one.device.person.profile();
        let into = one.device.person.home.path().join("fetched");
        let folder = Folder::open(&into, FolderOptions::default()).unwrap();
        let before = files_in(&into).len();
        let (mut unpair, mut stops) = (None, false);
        if let Some(by) = unpairs.filter(|_| may) {
            let (happens, ends) = self.unpairs(pair, by);
            (unpair, stops) = (Some(happens), ends);
        }
        let session = node.connect_v2(&link, SOON, Some(&profile)).await;
        let session = session.map_err(|error| self.lost(&error))?;
        let session = session.trusting(&state).unwrap();
        let choose = move |offer: Incoming| -> BoxFuture<v2::Chosen> {
            let to: Box<dyn peerdrop::Destination> =
                Box::new(folder.delivery(&offer.peer, &offer.delivery_id));
            Box::pin(async move {
                if let Some(happens) = unpair {
                    happens();
                }
                yes.then_some((offer.items, to))
                    .ok_or(DeclineReason::UserDeclined)
            })
        };
        let options = peerdrop::FetchOptions::default();
        let fetched = session.fetch(&state, None, options, choose).await;
        let saved = files_in(&into).len() - before;
        let good = may && yes && !stops;
        let refused = matches!(fetched, Err(Error::Declined(DeclineReason::Unauthorized)));
        if saved != usize::from(good) || (!may && !refused) {
            let what =
                format!("a fetch that may {may} and stops {stops} saved {saved}: {fetched:?}");
            return Err(self.fail("unpaired-stays-out", &what));
        }
        Ok(())
    }

    async fn offer(
        &mut self,
        pair: (usize, usize),
        says: &str,
        by_token: bool,
        unpairs: Option<By>,
    ) -> R {
        let (one, to) = self.both(pair);
        let host = to.device.person.clone();
        *host.to_offers.lock().unwrap() = says.into();
        let secret = by_token.then(|| {
            let token = Token::new(Grant::Push("by-token".into()), Policy::AutoAccept);
            host.state.issue(&token).unwrap();
            token.secret
        });
        let link = to.device.node.link(Mode::Push, secret.clone()).await;
        let before = host.asked.lock().unwrap().len();
        let paired = to.trusts.contains_key(&one.id());
        let (node, state) = (one.device.node.clone(), one.device.state().clone());
        let profile = one.device.person.profile();
        let inbox = host.home.path().join("inbox");
        let there = files_in(&inbox).len();
        let mut stops = false;
        if let Some(by) = unpairs.filter(|_| paired) {
            let (happens, ends) = self.unpairs(pair, by);
            (*host.before_yes.lock().unwrap(), stops) = (Some(happens), ends);
        }
        let session = node.connect_v2(&link, SOON, Some(&profile));
        let items = vec![v2::from_text("hello")];
        let session = session.await.map_err(|error| self.lost(&error))?;
        let sent = session.trusting(&state).unwrap();
        let sent = sent
            .send(items, secret.as_ref(), SendOptions::default())
            .await;
        let got = match sent {
            Ok(report) if report.arrived() => "saved".to_owned(),
            Ok(report) => format!("{:?}", report.declined),
            Err(error) => format!("{error:?}"),
        };
        let asked = host.asked.lock().unwrap().len() - before;
        if stops {
            let refused = unpairs == Some(By::Starter) || got == "Some(Unauthorized)";
            if files_in(&inbox).len() != there || got == "saved" || !refused {
                let what = format!("a yes after the unpairing ended with {got}");
                return Err(self.fail("unpaired-stays-out", &what));
            }
        } else if by_token {
            if got != "saved" {
                let what = format!("a token no longer lets its holder in: {got}");
                return Err(self.fail("pairing-is-only-that", &what));
            }
        } else if !paired {
            if got != "Some(Unauthorized)" || asked != 0 {
                let what = format!("an offer of a peer that is not paired ended with {got}");
                return Err(self.fail("unpaired-stays-out", &what));
            }
        } else {
            let want = match says {
                "yes" => "saved",
                _ => "Some(UserDeclined)",
            };
            if got != want || asked != 1 {
                let what = format!("an offer of a paired peer ended with {got}, person: {says}");
                return Err(self.fail("pairing-is-only-that", &what));
            }
        }
        Ok(())
    }

    async fn apply(&mut self, pick: Pick) -> R {
        let Pick {
            op, pair, people, ..
        } = pick;
        let (one, to) = self.both(pair);
        match op {
            Op::PairQr => {
                if pick.opens {
                    to.open(Some(PairBy::Qr));
                }
                self.pair(pair, None, people).await?;
            }
            Op::PairCode | Op::WrongCode => {
                let used = to.shown.last().is_none_or(|shown| shown.over);
                if to.shown.is_empty() || (used && pick.opens && pick.older) {
                    to.open_code();
                } else if pick.opens && to.opened.is_none() {
                    to.open(Some(PairBy::Code));
                }
                let all = to.shown.len();
                let code = &to.shown[all - 1 - usize::from(pick.older) % all].code;
                let codes = match op {
                    Op::PairCode => vec![code.clone()],
                    _ if pick.opens => [0, 1, 0].map(|n| wrong(code, n)).into(),
                    _ => vec![wrong(code, 0)],
                };
                if op == Op::WrongCode && pick.there && pick.opens {
                    self.two_guesses(pair, codes).await?;
                } else {
                    for code in codes {
                        self.pair(pair, Some(code), people).await?;
                    }
                }
            }
            Op::OpenCode => to.open_code(),
            Op::CloseCodes => {
                to.by_person().close_codes(X_PAKE_PAIR).unwrap();
                to.shown.iter_mut().for_each(|shown| shown.over = true);
            }
            // As if the clock had moved.
            Op::Expire => {
                if let Some((file, mut record)) = to.kept_code().await {
                    record["expires_ms"] = 1.into();
                    std::fs::write(file, record.to_string()).unwrap();
                    to.shown.last_mut().unwrap().over = true;
                }
            }
            Op::Close => to.open(None),
            Op::Offer | Op::Token => {
                let no = people.theirs == "no" && op == Op::Offer;
                let says = if no { "no" } else { "yes" };
                // A token lets in with or without the pairing, so nobody unpairs there.
                let unpairs = pick.unpairs.filter(|_| op == Op::Offer);
                let says = if unpairs.is_some() { "yes" } else { says };
                self.offer(pair, says, op == Op::Token, unpairs).await?;
            }
            Op::Fetch => {
                let yes = people.ours != "no" || pick.unpairs.is_some();
                self.fetch(pair, yes, pick.unpairs).await?;
            }
            Op::Probe => {
                let link = to.device.link().await;
                let found = one.device.node.probe_v2(&link, SOON).await;
                let found = found.map_err(|error| self.lost(&error))?;
                let (one, to) = self.both(pair);
                let name = found.map(|found| found.profile.device_name);
                let wanted = to.trusts.contains_key(&one.id());
                if name != wanted.then(|| to.name().to_owned()) {
                    let what = format!("a probe found {name:?}");
                    return Err(self.fail("unpaired-stays-out", &what));
                }
            }
            Op::Unpair => {
                let id = one.id();
                let was = to.unpaired(&id);
                if to.by_person().unpair(&id).unwrap() != was {
                    let what = "unpairing says the wrong thing";
                    return Err(self.fail("unpaired-stays-out", what));
                }
            }
            // Set up anew: the same name, and nothing else of it.
            Op::NewKey => {
                to.stop().await;
                *to = Known::new(NAMES[pair.1]).await;
            }
            // All three: a device that ran on would also dial the old port of the
            // others, and another program of this computer may have it by now (#469).
            Op::Restart => {
                for known in &mut self.known {
                    // A code that was not made yet would end here.
                    known.kept_code().await;
                    known.stop().await;
                }
                for (known, name) in self.known.iter_mut().zip(NAMES) {
                    let (home, key) = (known.device.person.home.clone(), known.device.key);
                    known.device = Device::start(name, home, key, None).await;
                    known.device.person.shares();
                    known.opened = None; // its screen is gone
                }
            }
        }
        self.check_stores()
    }

    async fn step(&mut self, pick: Pick) -> R {
        self.trace.push(format!("{pick:?}"));
        for known in &mut self.known {
            known.there = pick.there;
        }
        match tokio::time::timeout(Duration::from_secs(20), self.apply(pick)).await {
            Ok(done) => done,
            Err(_) => Err(self.fail("both-say-yes", "this step never ended")),
        }
    }
}

fn picks(steps: usize) -> impl Strategy<Value = Vec<Pick>> {
    let op = proptest::strategy::Union::new_weighted(
        WEIGHTS
            .map(|(weight, op)| (weight, Just(op)))
            .into_iter()
            .collect(),
    );
    let ours = prop::sample::select(vec!["yes", "yes", "yes", "replace", "no"]);
    let theirs = prop::sample::select(vec!["yes", "yes", "yes", "replace", "no", "waits"]);
    let label = || prop::sample::select(vec![None, None, Some("phone")]);
    let people =
        (ours, theirs, label(), label()).prop_map(|(ours, theirs, our_label, their_label)| {
            People {
                ours,
                theirs,
                our_label,
                their_label,
            }
        });
    let (opens, older) = (
        prop::bool::weighted(2.0 / 3.0),
        prop::bool::weighted(1.0 / 3.0),
    );
    let pair = prop::sample::select(PAIRS.to_vec());
    let unpairs = prop::sample::select(vec![None, None, Some(By::Starter), Some(By::Other)]);
    let pick = (op, pair, people, opens, older, unpairs, any::<bool>()).prop_map(
        |(op, pair, people, opens, older, unpairs, there)| Pick {
            op,
            pair,
            people,
            opens,
            older,
            unpairs,
            there,
        },
    );
    prop::collection::vec(pick, 1..steps)
}

async fn run_case(picks: Vec<Pick>) -> R {
    let mut model = Model::new().await;
    let mut result = Ok(());
    for pick in picks {
        result = model.step(pick).await;
        if result.is_err() {
            break;
        }
    }
    for known in &mut model.known {
        known.stop().await;
    }
    result
}

fn runtime() -> tokio::runtime::Runtime {
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.worker_threads(2).enable_all().build().unwrap()
}

fn search(seed: u64, steps: usize) {
    let config = ProptestConfig {
        cases: 12,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        // A step that never ends is slow to repeat.
        max_shrink_time: 60_000,
        ..ProptestConfig::default()
    };
    let runtime = runtime();
    TestRunner::new(config)
        .run(&picks(steps), |picks| {
            runtime
                .block_on(run_case(picks))
                .map_err(TestCaseError::fail)
        })
        .unwrap_or_else(|error| panic!("PAIRING_MODEL_SEED={seed}: {error}"));
}

#[test]
fn pairing_model() {
    search(4183, 40);
}

/// The random run does not always come here.
#[test]
fn fixed_steps() {
    use Op::*;
    let says = |theirs, their_label| People {
        ours: "yes",
        theirs,
        our_label: None,
        their_label,
    };
    let yes = says("yes", None);
    let cases = [
        // The question names the old laptop, and the label is the phone's.
        vec![
            (PairQr, (1, 0), yes),
            (PairQr, (2, 0), yes),
            (NewKey, (0, 1), yes),
            (PairQr, (1, 0), says("replace", Some("phone"))),
            (PairQr, (1, 0), says("replace", None)),
        ],
        // Three guesses, also after a restart.
        vec![
            (OpenCode, (1, 0), yes),
            (WrongCode, (1, 0), yes),
            (Restart, (1, 0), yes),
            (PairCode, (2, 0), yes),
        ],
        vec![
            (OpenCode, (1, 0), yes),
            (Expire, (1, 0), yes),
            (PairCode, (1, 0), yes),
            (Expire, (1, 0), yes),
        ],
        vec![
            (OpenCode, (1, 0), yes),
            (CloseCodes, (1, 0), yes),
            (PairCode, (1, 0), yes),
        ],
        // The one that typed the code forgets no try.
        vec![
            (OpenCode, (1, 0), yes),
            (PairCode, (1, 0), yes),
            (Restart, (0, 1), yes),
            (PairCode, (1, 0), yes),
        ],
        // An unpaired peer stays out.
        vec![
            (PairQr, (1, 0), yes),
            (Unpair, (1, 0), yes),
            (Unpair, (1, 0), yes),
            (Probe, (1, 0), yes),
            (Restart, (1, 0), yes),
            (Offer, (1, 0), yes),
            (Token, (1, 0), yes),
            (PairQr, (1, 0), yes),
            (Offer, (1, 0), yes),
        ],
    ];
    let runtime = runtime();
    for case in cases {
        let picks = case.into_iter().map(|(op, pair, people)| Pick {
            op,
            pair,
            people,
            opens: true,
            older: false,
            unpairs: None,
            there: false,
        });
        runtime.block_on(run_case(picks.collect())).unwrap();
    }
    // Guess at the older of two open codes in both processes.
    let picks = [OpenCode, OpenCode, WrongCode].map(|op| Pick {
        op,
        pair: (1, 0),
        people: yes,
        opens: true,
        older: true,
        unpairs: None,
        there: true,
    });
    runtime.block_on(run_case(picks.into())).unwrap();
    // Unpaired while the person thinks.
    for op in [Offer, Fetch] {
        for by in [By::Starter, By::Other] {
            let steps = [(PairQr, None), (op, Some(by)), (op, None)];
            let picks = steps.map(|(op, unpairs)| Pick {
                op,
                pair: (1, 0),
                people: yes,
                opens: true,
                older: false,
                unpairs,
                there: by == By::Other,
            });
            runtime.block_on(run_case(picks.into())).unwrap();
        }
    }
}

/// A second process cannot change either peer while the first claims a name.
#[test]
fn a_pairing_keeps_the_name_until_it_is_saved() {
    use peerdrop::state::Storage;

    let dir = tempfile::tempdir().unwrap();
    let open = || Files::open(dir.path()).unwrap();
    let state = State::new(open().wait_at_most(Duration::ZERO));
    let link = || Link::new(SecretKey::generate().public().to_string(), Mode::Push);
    let phone = state.import_paired(link(), "Phone", 1).unwrap();
    let _held = open().exclusive().unwrap();
    assert!(state.unpair(&phone.peer).unwrap_err().is_locked());
    let attempt = state.import_paired(link(), "phone", 2);
    assert!(matches!(attempt, Err(Error::State(e)) if e.is_locked()));
    assert_eq!(state.peers().unwrap(), [phone]);
}

/// Rounds with the seeds from `PAIRING_MODEL_SEED` up, for
/// `PAIRING_MODEL_SECONDS` (one round without it). It ends by itself, so that a
/// timeout is a failure.
#[test]
#[ignore = "nightly long random search"]
fn pairing_model_long() {
    // The nightly model runs without the hold and receive grant features.
    a_pairing_keeps_the_name_until_it_is_saved();
    let number = |name| std::env::var(name).map_or(0, |v| v.parse::<u64>().expect(name));
    let end = std::time::Instant::now() + Duration::from_secs(number("PAIRING_MODEL_SECONDS"));
    for seed in number("PAIRING_MODEL_SEED").. {
        eprintln!("PAIRING_MODEL_SEED={seed}");
        search(seed, 60);
        if std::time::Instant::now() >= end {
            break;
        }
    }
}
