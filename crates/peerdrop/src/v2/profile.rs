//! The answer to a `probe`, of a peer that shows itself (§10.2).

use serde::{Deserialize, Serialize};

use super::hello::{Hello, described};
use super::{Labels, PROTOCOL};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Profile {
    pub protocol: u32,
    /// The four labels are for people, and prove nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    pub capabilities: Vec<String>,
}

/// What a `hello` says of the peer itself.
impl From<Hello> for Profile {
    fn from(hello: Hello) -> Self {
        Self {
            protocol: hello.protocol,
            app: hello.app,
            app_version: hello.app_version,
            device_name: hello.device_name,
            device_kind: hello.device_kind,
            capabilities: hello.capabilities,
        }
    }
}

impl Profile {
    /// How the peer describes itself, fit to show.
    #[must_use]
    pub fn labels(&self) -> Labels {
        let names = [&self.app, &self.app_version, &self.device_name];
        Labels::shown(names, self.device_kind.as_deref())
    }

    pub(crate) fn valid(&self) -> bool {
        let names = [&self.app, &self.app_version, &self.device_name];
        self.protocol == PROTOCOL && described(names, self.device_kind.as_ref(), &self.capabilities)
    }
}
