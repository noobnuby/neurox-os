//! Typed agentd API methods.
//!
//! Each method is a zero-sized type implementing [`Method`], which ties the
//! wire name to its parameter and result types so the client and server can
//! never disagree about them.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// An agentd API method.
pub trait Method {
    /// JSON-RPC method name, `<namespace>.<verb>`.
    const NAME: &'static str;
    /// Parameters. `()` means the method takes none (`params` absent or null).
    type Params: Serialize + DeserializeOwned;
    /// Result returned on success.
    type Result: Serialize + DeserializeOwned;
}

/// `agentd.version`: version of the running daemon and its API.
#[derive(Debug, Clone, Copy)]
pub struct Version;

impl Method for Version {
    const NAME: &'static str = "agentd.version";
    type Params = ();
    type Result = VersionInfo;
}

/// Version information reported by a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    pub api_version: u32,
}

impl VersionInfo {
    /// Version information of the binary this crate is linked into.
    pub fn current() -> Self {
        Self {
            version: crate::VERSION.to_owned(),
            api_version: crate::API_VERSION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_info_round_trips() -> Result<(), serde_json::Error> {
        let info = VersionInfo::current();
        let json = serde_json::to_value(&info)?;
        assert_eq!(json["version"], crate::VERSION);
        assert_eq!(json["api_version"], crate::API_VERSION);
        assert_eq!(serde_json::from_value::<VersionInfo>(json)?, info);
        Ok(())
    }

    #[test]
    fn unit_params_accept_null_only() {
        assert!(
            serde_json::from_value::<<Version as Method>::Params>(serde_json::Value::Null).is_ok()
        );
        assert!(
            serde_json::from_value::<<Version as Method>::Params>(serde_json::json!({"x": 1}))
                .is_err()
        );
    }
}
