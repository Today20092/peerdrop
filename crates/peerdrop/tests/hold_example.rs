//! Three processes of `examples/hold.rs` on this computer: a file goes through
//! the holder while its sender is gone, or straight to the recipient.
//!
//! `cargo test` for the whole package builds the example too. For this test alone:
//! `cargo build --features unstable-hold --example hold`, and then
//! `cargo test --features unstable-hold --test hold_example`.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use iroh::SecretKey;
use peerdrop::link::{Link, Mode};
use peerdrop::state::{Files, State};
use serde_json::Value;

const SOON: Duration = Duration::from_secs(60);

fn example(args: &[&str]) -> Command {
    let here = std::env::current_exe().unwrap();
    // Cargo puts it in `examples` of the folder that has this test somewhere below.
    let name = format!("examples/hold{}", std::env::consts::EXE_SUFFIX);
    let mut found = here.ancestors().map(|folder| folder.join(&name));
    let found = found.find(|path| path.is_file());
    let program = found.expect("no example: see the top of this test");
    // `cargo test --test hold_example` leaves an old one as it is.
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/hold.rs");
    let changed = |path: &Path| path.metadata().unwrap().modified().unwrap();
    let old = changed(&program) < changed(&source);
    assert!(!old, "an old example: see the top of this test");
    let mut command = Command::new(program);
    command.args(args).env("PEERDROP_TEST_LOOPBACK", "1");
    command
}

/// One run of the example.
struct Run {
    child: Child,
    typed: ChildStdin,
    lines: Receiver<Value>,
}

impl Run {
    fn next(&self) -> Value {
        let line = self.lines.recv_timeout(SOON).unwrap();
        assert_eq!(line["experiment"], "x-peerdrop-hold", "{line}");
        line
    }

    fn answers(&mut self, text: &str) {
        writeln!(self.typed, "{text}").unwrap();
    }

    /// The rest of its lines, once it ended well.
    fn rest(mut self) -> Vec<Value> {
        let rest = std::iter::from_fn(|| self.lines.recv_timeout(SOON).ok()).collect();
        assert!(self.child.wait().unwrap().success());
        rest
    }

    fn last(self) -> Value {
        self.rest().pop().unwrap()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Device {
    home: tempfile::TempDir,
    id: String,
}

impl Device {
    fn new(seed: u8) -> Self {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("key"), [seed; 32]).unwrap();
        let id = SecretKey::from_bytes(&[seed; 32]).public().to_string();
        Self { home, id }
    }

    /// As `examples/pair.rs` leaves it.
    fn paired_with(&self, others: [&Self; 2]) {
        for other in others {
            self.paired_at(Link::new(other.id.clone(), Mode::Push));
        }
    }

    fn paired_at(&self, link: Link) {
        let state = State::new(Files::open(self.home.path().join("state")).unwrap());
        let label = link.peer[..8].to_owned();
        state.import_paired(link, &label, 1).unwrap();
    }

    fn args<'a>(&'a self, args: &[&'a str]) -> Vec<&'a str> {
        [&[self.home.path().to_str().unwrap()], args, &["--local"]].concat()
    }

    fn run(&self, args: &[&str]) -> Run {
        let mut command = example(&self.args(args));
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let (typed, said) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let (to, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(said).lines().map_while(Result::ok) {
                let _ = to.send(serde_json::from_str(&line).unwrap());
            }
        });
        Run {
            child,
            typed,
            lines,
        }
    }

    /// Runs one that has to fail before it says anything, and returns why.
    fn refused(&self, args: &[&str]) -> String {
        refused(&self.args(args))
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.home.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Changes what this sender stored about its last placement.
    fn change_last(&self, change: impl FnOnce(&mut Value)) {
        let path = self.home.path().join("state/hold-sent.json");
        let mut all: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(all.as_array_mut().unwrap().last_mut().unwrap());
        std::fs::write(path, all.to_string()).unwrap();
    }

    fn inbox(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.home.path().join("in")).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| !name.starts_with('.')).collect();
        names.sort();
        names
    }
}

fn refused(args: &[&str]) -> String {
    let ended = example(args).stdin(Stdio::null()).output().unwrap();
    assert!(!ended.status.success());
    assert!(ended.stdout.is_empty(), "{ended:?}");
    String::from_utf8_lossy(&ended.stderr).into_owned()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn a_file_goes_through_the_holder_or_straight() {
    let (r, s, h) = (Device::new(1), Device::new(2), Device::new(3));
    r.paired_with([&s, &h]);
    h.paired_with([&r, &s]);
    let holding = h.run(&["keep", "100000000"]);
    let to_h = holding.next()["link"].as_str().unwrap().to_owned();
    // The sender knows where the holder is, so that its id is enough.
    s.paired_at(peerdrop::v2::link::parse(&to_h).unwrap());
    s.paired_at(Link::new(r.id.clone(), Mode::Push));
    let bytes: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();
    let first = s.file("first.bin", &bytes);

    // Nobody asks the holder before the recipient chose it.
    let why = s.refused(&["send", text(&first), &to_h, &r.id]);
    assert!(why.contains("did not let this device"), "{why}");
    let giving = r.run(&["choose", &s.id, &h.id]);
    let to_r = giving.next()["link"].as_str().unwrap().to_owned();
    let met = s.run(&["meet", &to_r]).last();
    assert_eq!(met["holders"], serde_json::json!([h.id]));
    assert_eq!(giving.last()["given_to"], *s.id);

    // The sender hands it over, and its process ends. The recipient is away.
    let sent = s.run(&["send", text(&first), &h.id, &r.id]).last();
    assert_eq!(sent["placement"], "held", "{sent}");
    assert_eq!(sent["outcome"], "open");
    assert_eq!(sent["may_disconnect"], true);

    let mut there = r.run(&["receive", &to_h]);
    let to_r = there.next()["link"].as_str().unwrap().to_owned();
    let offer = there.next();
    assert_eq!(
        (&offer["sender"], &offer["holder"]),
        (&s.id.clone().into(), &h.id.clone().into())
    );
    assert!(
        !r.home.path().join("in/first.bin").exists(),
        "saved without a yes"
    );
    there.answers("yes");
    assert_eq!(there.next()["received"], true);
    assert_eq!(
        std::fs::read(r.home.path().join("in/first.bin")).unwrap(),
        bytes
    );
    assert_eq!(holding.next()["outcome"], "saved");
    let known = s.run(&["status", &to_h]).last();
    assert_eq!(known["outcome"], "saved", "{known}");

    // Now both are there. The recipient answers the sender itself.
    for (name, answer, outcome) in [("second", "yes", "saved"), ("third", "no", "declined")] {
        let file = s.file(name, name.as_bytes());
        let sending = s.run(&["send", text(&file), &to_h, &to_r, "--direct"]);
        let offer = there.next();
        assert_eq!(offer["offer"], serde_json::json!([name]));
        assert!(offer["holder"].is_null());
        there.answers(answer);
        if answer == "yes" {
            assert_eq!(there.next()["received"], true);
        }
        let sent = sending.last();
        assert_eq!(sent["outcome"], outcome, "{sent}");
        assert_eq!(sent["placement"], "gone");
        assert_eq!(sent["may_disconnect"], true);
    }
    assert_eq!(r.inbox(), ["first.bin", "second"]);

    // A no while a large file is still on its way to the holder ends that too.
    let large = s.file("large", &vec![7; 64 << 20]);
    let sending = s.run(&["send", text(&large), &to_h, &to_r, "--direct"]);
    assert_eq!(there.next()["offer"], serde_json::json!(["large"]));
    there.answers("no");
    let said = sending.rest();
    assert_eq!(said.last().unwrap()["outcome"], "declined");
    let whole = said.iter().any(|line| line["placement"] == "standby");
    assert!(!whole, "the holder got all of a refused file: {said:?}");

    // Only the first of these is asked. A second one waits behind it, and both end
    // before an answer. So the next question is about the file that is still there.
    let mut last = Value::Null;
    for name in ["asked", "waits", "stays"] {
        let file = s.file(name, name.as_bytes());
        last = s.run(&["send", text(&file), &to_h, &r.id]).last();
        assert_eq!(last["placement"], "held", "{last}");
        if name == "stays" {
            break;
        }
        if name == "asked" {
            assert_eq!(there.next()["offer"], name);
        } else {
            // Nothing shows that it waits. Too short a time only makes this test weaker.
            std::thread::sleep(Duration::from_secs(8));
        }
        let id = last["hold_id"].as_str().unwrap();
        let mut stopped = s.run(&["stop", id, &to_h]).last();
        // The holder ends the pickup first.
        for _ in 0..50 {
            if stopped["placement"] != "stopping" {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
            stopped = s.run(&["status", &to_h]).last();
        }
        assert_eq!(stopped["placement"], "gone", "{stopped}");
    }
    there.answers("yes");
    assert_eq!(there.next()["offer"], "stays");

    // The time is over after the holder had the file: it may have arrived.
    let stays = s.home.path().join("stays");
    let again = ["send", text(&stays), &to_h, &r.id];
    s.change_last(|sent| sent["commit"][1] = 1.into());
    let known = s.run(&["status"]).last();
    assert_eq!(known["hold_id"], last["hold_id"]);
    assert_eq!(known["outcome"], "unconfirmed", "{known}");
    let ended = example(&s.args(&again)).output().unwrap();
    let why = String::from_utf8_lossy(&ended.stderr);
    assert!(
        !ended.status.success() && why.contains("may have arrived"),
        "{why}"
    );
    // And before the holder had all of it: the sender may send it again.
    s.change_last(|sent| {
        sent["commit"] = Value::Null;
        sent["file"]["confirmed"] = false.into();
        sent["state"] = "expired".into();
    });
    let known = s.run(&["status"]).last();
    assert_eq!(known["outcome"], "open", "{known}");
    let sent = s.run(&again).last();
    assert_eq!(sent["placement"], "held", "{sent}");
    assert_ne!(sent["hold_id"], last["hold_id"]);

    // A link of somebody else, though everything but its key is right.
    let other = Device::new(4);
    let theirs = to_h.replace(&h.id, &other.id);
    let why = s.refused(&["send", text(&first), &theirs, &r.id]);
    assert!(why.contains("no device that is paired"), "{why}");
}

#[test]
fn it_takes_no_home_of_the_command() {
    assert!(refused(&[]).contains("examples/hold.rs"));
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join(".peerdrop");
    let why = refused(&[text(&home), "status"]);
    assert!(why.contains("the home of `peerdrop`"), "{why}");
    assert!(!home.exists());
}
