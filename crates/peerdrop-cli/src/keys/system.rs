//! The store for secrets that this system has, called directly.
//!
//! An entry holds the identity key of one home, in the form of its `key` file.
//! Nothing here asks a person, except [`unlock`] and a [`read`] with `ask`.

/// Why the store did not do it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// It needs a person first.
    #[allow(dead_code, reason = "Windows has no such state")]
    Locked,
    /// There is none, or it does not work. Says why, and holds no secret.
    Unavailable(String),
    /// No answer in time: it may still do it later.
    Silent,
}

pub type Result<T> = std::result::Result<T, Refused>;

pub use sys::{delete, read, unlock, write};

/// The name of all entries, so that a person finds them.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const SERVICE: &str = "PeerDrop";

#[cfg(windows)]
mod sys {
    use std::io::Error;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    use super::{Refused, Result, SERVICE};

    fn wide(entry: &str) -> Vec<u16> {
        let name = format!("{SERVICE}/{entry}");
        name.encode_utf16().chain([0]).collect()
    }

    /// `None` if there is no such entry.
    fn check(ok: i32) -> Result<Option<()>> {
        if ok != 0 {
            return Ok(Some(()));
        }
        match Error::last_os_error().raw_os_error() {
            Some(code) if code == ERROR_NOT_FOUND as i32 => Ok(None),
            code => Err(refused(code.unwrap_or_default())),
        }
    }

    /// Such as 1312, no logon session: over SSH with a key, Windows has no
    /// credentials of this user at hand.
    pub(super) fn refused(code: i32) -> Refused {
        Refused::Unavailable(format!("Credential Manager gave error {code}"))
    }

    pub fn read(entry: &str, _ask: bool) -> Result<Option<Vec<u8>>> {
        let (name, mut found) = (wide(entry), null_mut::<CREDENTIALW>());
        // SAFETY: the name ends in 0, and Windows sets `found` if it says yes.
        if check(unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) })?.is_none() {
            return Ok(None);
        }
        // SAFETY: `found` is a credential until `CredFree`, and its blob is as
        // long as it says. An empty one may be null.
        unsafe {
            let (blob, len) = ((*found).CredentialBlob, (*found).CredentialBlobSize);
            let secret = match blob.is_null() {
                true => Vec::new(),
                false => std::slice::from_raw_parts(blob, len as usize).to_vec(),
            };
            CredFree(found.cast());
            Ok(Some(secret))
        }
    }

    pub fn write(entry: &str, secret: &[u8]) -> Result<()> {
        let (mut name, mut secret) = (wide(entry), secret.to_vec());
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_mut_ptr(),
            // On this computer alone: it does not roam to others of a domain.
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..CREDENTIALW::default()
        };
        // SAFETY: Windows only reads it, and what it points to outlives the call.
        check(unsafe { CredWriteW(&credential, 0) })?.ok_or_else(|| refused(ERROR_NOT_FOUND as i32))
    }

    pub fn delete(entry: &str) -> Result<()> {
        // SAFETY: the name ends in 0.
        check(unsafe { CredDeleteW(wide(entry).as_ptr(), CRED_TYPE_GENERIC, 0) }).map(drop)
    }

    /// It is open as long as the user is signed in.
    pub fn unlock(_entry: &str) -> Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use security_framework::base::Error;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework::passwords;

    use super::{Refused, Result, SERVICE};

    const NOT_FOUND: i32 = -25300;
    /// It would have to ask, or the person said no.
    const NEEDS_A_PERSON: [i32; 3] = [-25308, -25293, -128];

    fn refused(error: Error) -> Refused {
        match error.code() {
            code if NEEDS_A_PERSON.contains(&code) => Refused::Locked,
            code => Refused::Unavailable(format!("Keychain gave error {code}")),
        }
    }

    /// Runs `work` while the Keychain fails where it would ask.
    fn quietly<T>(work: impl FnOnce() -> security_framework::base::Result<T>) -> Result<Option<T>> {
        let _quiet = SecKeychain::disable_user_interaction().map_err(refused)?;
        found(work())
    }

    fn found<T>(result: security_framework::base::Result<T>) -> Result<Option<T>> {
        match result {
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            result => result.map(Some).map_err(refused),
        }
    }

    pub fn read(entry: &str, ask: bool) -> Result<Option<Vec<u8>>> {
        let options = passwords::PasswordOptions::new_generic_password(SERVICE, entry);
        let read = || passwords::generic_password(options);
        if ask { found(read()) } else { quietly(read) }
    }

    pub fn write(entry: &str, secret: &[u8]) -> Result<()> {
        quietly(|| passwords::set_generic_password(SERVICE, entry, secret)).map(drop)
    }

    pub fn delete(entry: &str) -> Result<()> {
        quietly(|| passwords::delete_generic_password(SERVICE, entry)).map(drop)
    }

    pub fn unlock(_entry: &str) -> Result<()> {
        let keychain = SecKeychain::default();
        keychain.and_then(|mut k| k.unlock(None)).map_err(refused)
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use std::collections::HashMap;

    use n0_future::StreamExt;
    use zbus::{Connection, Error, ObjectPath, OwnedObjectPath, OwnedVariant, Proxy, Variant};

    use super::{Refused, Result, SERVICE};

    const BUS: &str = "org.freedesktop.secrets";
    const ROOT: &str = "/org/freedesktop/secrets";

    /// A secret as it travels: session, parameters, value and type.
    type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

    impl From<Error> for Refused {
        fn from(error: Error) -> Self {
            // Only the name of an error: its text comes from another program.
            let why = match &error {
                Error::MethodError(name, ..) if name.ends_with(".IsLocked") => return Self::Locked,
                Error::MethodError(name, ..) => format!("Secret Service gave {}", name.as_str()),
                _ => "no Secret Service answers on this session's D-Bus".to_owned(),
            };
            Self::Unavailable(why)
        }
    }

    /// The session's D-Bus, with a runtime of its own, as the caller's thread
    /// belongs to nobody else.
    fn on_the_bus<T>(work: impl AsyncFnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        let runtime = runtime.enable_all().build();
        let runtime = runtime.map_err(|e| Refused::Unavailable(e.to_string()))?;
        runtime.block_on(async { work(&Connection::session().await?).await })
    }

    async fn at<'a>(bus: &Connection, path: &ObjectPath<'a>, kind: &str) -> Result<Proxy<'a>> {
        let interface = format!("org.freedesktop.Secret.{kind}");
        Ok(Proxy::new(bus, BUS, path.clone(), interface).await?)
    }

    async fn service(bus: &Connection) -> Result<Proxy<'static>> {
        at(bus, &ObjectPath::from_static_str_unchecked(ROOT), "Service").await
    }

    /// Without encryption of its own: only this user can listen on this bus,
    /// and this user can ask for the secret itself.
    async fn session(service: &Proxy<'_>) -> Result<OwnedObjectPath> {
        let plain = ("plain", Variant::from(""));
        let (_, session): (OwnedVariant, OwnedObjectPath) =
            service.call("OpenSession", &plain).await?;
        Ok(session)
    }

    fn named(entry: &str) -> HashMap<&str, &str> {
        HashMap::from([("application", "peerdrop"), ("entry", entry)])
    }

    /// The items of `entry` in open keyrings, and those in locked ones.
    async fn search(service: &Proxy<'_>, entry: &str) -> Result<[Vec<OwnedObjectPath>; 2]> {
        let (open, locked) = service.call("SearchItems", &(named(entry),)).await?;
        Ok([open, locked])
    }

    async fn find(bus: &Connection, entry: &str) -> Result<Option<OwnedObjectPath>> {
        let [open, locked] = search(&service(bus).await?, entry).await?;
        if let Some(found) = open.into_iter().next() {
            return Ok(Some(found));
        }
        if !locked.is_empty() {
            return Err(Refused::Locked);
        }
        // KeePassXC lists nothing of a locked keyring. Entries go to the
        // default one, so another that is locked says nothing about them.
        match default_collection(bus).await? {
            Some(keyring) if keyring.get_property("Locked").await? => Err(Refused::Locked),
            _ => Ok(None),
        }
    }

    async fn default_collection(bus: &Connection) -> Result<Option<Proxy<'static>>> {
        let service = service(bus).await?;
        let path: OwnedObjectPath = service.call("ReadAlias", &("default",)).await?;
        if path.as_str() == "/" {
            return Ok(None);
        }
        at(bus, &path.into_inner(), "Collection").await.map(Some)
    }

    /// Where new entries go.
    async fn collection(bus: &Connection) -> Result<Proxy<'static>> {
        let none = || Refused::Unavailable("the Secret Service has no default keyring".into());
        default_collection(bus).await?.ok_or_else(none)
    }

    /// A prompt that nobody runs changes nothing.
    fn unprompted(prompt: &OwnedObjectPath) -> Result<()> {
        match prompt.as_str() {
            "/" => Ok(()),
            _ => Err(Refused::Locked),
        }
    }

    pub fn read(entry: &str, _ask: bool) -> Result<Option<Vec<u8>>> {
        on_the_bus(async |bus| {
            let Some(item) = find(bus, entry).await? else {
                return Ok(None);
            };
            let session = session(&service(bus).await?).await?;
            let item = at(bus, &item.into_inner(), "Item").await?;
            let (secret,): (Secret,) = item.call("GetSecret", &(session,)).await?;
            Ok(Some(secret.2))
        })
    }

    pub fn write(entry: &str, secret: &[u8]) -> Result<()> {
        on_the_bus(async |bus| {
            let collection = collection(bus).await?;
            if collection.get_property("Locked").await? {
                return Err(Refused::Locked);
            }
            let label = format!("{SERVICE}/{entry}");
            let about = HashMap::from([
                ("org.freedesktop.Secret.Item.Label", Variant::from(label)),
                (
                    "org.freedesktop.Secret.Item.Attributes",
                    Variant::from(named(entry)),
                ),
            ]);
            let session = session(&service(bus).await?).await?;
            let secret: Secret = (session, Vec::new(), secret.to_vec(), "text/plain".into());
            let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = collection
                .call("CreateItem", &(about, secret, true))
                .await?;
            unprompted(&prompt)
        })
    }

    pub fn delete(entry: &str) -> Result<()> {
        on_the_bus(async |bus| {
            let Some(item) = find(bus, entry).await? else {
                return Ok(());
            };
            let item = at(bus, &item.into_inner(), "Item").await?;
            let prompt: OwnedObjectPath = item.call("Delete", &()).await?;
            unprompted(&prompt)
        })
    }

    pub fn unlock(entry: &str) -> Result<()> {
        on_the_bus(async |bus| ask_to_open(bus, entry).await)
    }

    async fn ask_to_open(bus: &Connection, entry: &str) -> Result<()> {
        let service = service(bus).await?;
        let [open, mut closed] = search(&service, entry).await?;
        if !open.is_empty() {
            return Ok(());
        }
        if closed.is_empty() {
            closed.push(collection(bus).await?.path().to_owned().into());
        }
        // An item opens with its keyring, which need not be the default one.
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
            service.call("Unlock", &(closed,)).await?;
        if prompt.as_str() == "/" {
            return Ok(());
        }
        let prompt = at(bus, &prompt.into_inner(), "Prompt").await?;
        let mut done = prompt.receive_signal("Completed").await?;
        let _: () = prompt.call("Prompt", &("",)).await?;
        let done = done.next().await.ok_or(Refused::Locked)?;
        let (dismissed, _): (bool, OwnedVariant) = done.body().deserialize()?;
        if dismissed {
            Err(Refused::Locked)
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::{Arc, Mutex};

        use zbus::connection::Builder;
        use zbus::{Guid, interface, object_server::SignalEmitter};

        use super::*;

        const DEFAULT: &str = "/org/freedesktop/secrets/collection/mine";
        const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";

        /// A Secret Service that lists nothing of a locked keyring, as KeePassXC
        /// does.
        #[derive(Clone, Default)]
        struct Shy(Arc<Mutex<State>>);

        #[derive(Default)]
        struct State {
            no_default: bool,
            locked: bool,
            /// Whether the default keyring has the entry.
            item: bool,
        }

        fn path(path: &str) -> OwnedObjectPath {
            OwnedObjectPath::try_from(path).unwrap()
        }

        #[interface(name = "org.freedesktop.Secret.Service")]
        impl Shy {
            fn search_items(
                &self,
                _about: HashMap<String, String>,
            ) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
                let state = self.0.lock().unwrap();
                let shown = state.item && !state.locked;
                let open = shown.then(|| path(&format!("{DEFAULT}/1")));
                (open.into_iter().collect(), Vec::new())
            }

            fn read_alias(&self, name: &str) -> OwnedObjectPath {
                let none = name != "default" || self.0.lock().unwrap().no_default;
                path(if none { "/" } else { DEFAULT })
            }

            fn unlock(
                &self,
                objects: Vec<OwnedObjectPath>,
            ) -> (Vec<OwnedObjectPath>, OwnedObjectPath) {
                assert_eq!(objects, [path(DEFAULT)]);
                (Vec::new(), path(PROMPT))
            }
        }

        struct Keyring(Shy);

        #[interface(name = "org.freedesktop.Secret.Collection")]
        impl Keyring {
            #[zbus(property)]
            fn locked(&self) -> bool {
                self.0.0.lock().unwrap().locked
            }
        }

        /// A person who says yes.
        struct Yes(Shy);

        #[interface(name = "org.freedesktop.Secret.Prompt")]
        impl Yes {
            async fn prompt(
                &self,
                _window: &str,
                #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
            ) {
                self.0.0.lock().unwrap().locked = false;
                let done = Self::completed(&emitter, false, Variant::from(""));
                done.await.unwrap();
            }

            #[zbus(signal)]
            async fn completed(
                emitter: &SignalEmitter<'_>,
                dismissed: bool,
                result: Variant<'_>,
            ) -> zbus::Result<()>;
        }

        /// Both ends of a connection of its own: no test sees a real keyring.
        async fn connected(shy: &Shy) -> [Connection; 2] {
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            let server = Builder::unix_stream(theirs)
                .server(Guid::generate())
                .p2p()
                .serve_at(ROOT, shy.clone())
                .serve_at(DEFAULT, Keyring(shy.clone()))
                .serve_at(PROMPT, Yes(shy.clone()))
                .build();
            let client = Builder::unix_stream(ours).p2p().build();
            let (server, client) = tokio::try_join!(server, client).unwrap();
            [server, client]
        }

        #[tokio::test]
        async fn a_locked_keyring_that_lists_nothing_is_locked_and_opens() {
            let shy = Shy::default();
            let [_server, bus] = connected(&shy).await;
            assert_eq!(find(&bus, "one").await, Ok(None));
            {
                let mut state = shy.0.lock().unwrap();
                (state.locked, state.item) = (true, true);
            }
            assert_eq!(find(&bus, "one").await, Err(Refused::Locked));
            ask_to_open(&bus, "one").await.unwrap();
            assert!(find(&bus, "one").await.unwrap().is_some());
        }

        #[tokio::test]
        async fn without_a_default_keyring_an_entry_is_just_not_there() {
            let shy = Shy::default();
            let [_server, bus] = connected(&shy).await;
            {
                let mut state = shy.0.lock().unwrap();
                (state.locked, state.no_default) = (true, true);
            }
            assert_eq!(find(&bus, "one").await, Ok(None));
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod sys {
    use super::{Refused, Result};

    fn none<T>() -> Result<T> {
        Err(Refused::Unavailable(
            "peerdrop knows no store on this system".into(),
        ))
    }

    pub fn read(_: &str, _: bool) -> Result<Option<Vec<u8>>> {
        none()
    }

    pub fn write(_: &str, _: &[u8]) -> Result<()> {
        none()
    }

    pub fn delete(_: &str) -> Result<()> {
        none()
    }

    pub fn unlock(_: &str) -> Result<()> {
        none()
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// What a session without a store, such as SSH with a key, runs into.
    #[test]
    fn no_logon_session_is_a_store_that_is_not_there() {
        let Refused::Unavailable(why) = sys::refused(1312) else {
            panic!("it is not locked");
        };
        assert!(why.contains("1312"));
    }
}
