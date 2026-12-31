//! The user's CSRS-PPP account, kept in the user's home directory: a
//! survey's directory may be passed on.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

const ACCOUNT_FILE: &str = "gps-survey/account.toml";

/// Why there is no account to submit with.
#[derive(Debug, Error)]
pub(crate) enum AccountError {
    #[error("neither XDG_CONFIG_HOME nor HOME is set")]
    NoHome,
    #[error(
        "{}: {source}\nit needs a line: user_name = \"your CSRS user ID\"\n\
         and, to be sent the results too: email = \"you@example.com\"",
        path.display()
    )]
    Io { path: PathBuf, source: io::Error },
    #[error("{}: {source}", path.display())]
    Settings {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{}: {name} is empty or has a space in it", path.display())]
    Text { path: PathBuf, name: &'static str },
}

/// Who submits.  The service asks for no password.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Account {
    /// The CSRS user ID, most often an email address.
    pub(crate) user_name: String,
    /// Where the service is to send the results as well.
    pub(crate) email: Option<String>,
}

impl Account {
    /// Where the account is kept.
    pub(crate) fn path() -> Result<PathBuf, AccountError> {
        let set = |name| env::var_os(name).filter(|value| !value.is_empty());
        set("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| set("HOME").map(|home| Path::new(&home).join(".config")))
            .map(|directory| directory.join(ACCOUNT_FILE))
            .ok_or(AccountError::NoHome)
    }

    pub(crate) fn read(path: &Path) -> Result<Self, AccountError> {
        let text = fs::read_to_string(path).map_err(|source| AccountError::Io {
            path: path.to_owned(),
            source,
        })?;
        let account: Self = toml::from_str(&text).map_err(|source| AccountError::Settings {
            path: path.to_owned(),
            source: Box::new(source),
        })?;
        for (name, value) in [
            ("user_name", Some(&account.user_name)),
            ("email", account.email.as_ref()),
        ] {
            if value
                .is_some_and(|text| text.is_empty() || !text.chars().all(|c| c.is_ascii_graphic()))
            {
                return Err(AccountError::Text {
                    path: path.to_owned(),
                    name,
                });
            }
        }
        Ok(account)
    }
}

#[cfg(test)]
mod tests {
    use super::{Account, AccountError};
    use std::fs;

    fn read(text: &str) -> Result<Account, AccountError> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("account.toml");
        fs::write(&path, text).unwrap();
        Account::read(&path)
    }

    #[test]
    fn an_account_needs_a_user_name_alone() {
        let account = read("user_name = \"someone\"\n").unwrap();
        assert_eq!(account.user_name, "someone");
        assert_eq!(account.email, None);
    }

    #[test]
    fn refuses_what_is_no_name() {
        for name in ["", "some one", "a\\r\\nb"] {
            let refused = read(&format!("user_name = \"{name}\"\n"));
            assert!(matches!(refused, Err(AccountError::Text { .. })), "{name}");
        }
        assert!(read("password = \"x\"\nuser_name = \"y\"\n").is_err());
    }
}
