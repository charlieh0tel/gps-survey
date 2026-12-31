//! Talks to the web service of CSRS-PPP that NRCan's own `PPPdirect`
//! uses, as its version 2.2.4 does.

use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use thiserror::Error;
use ureq::http::Response;
use ureq::{Agent, Body};

use crate::account::Account;

pub(crate) const ADDRESS: &str = "https://webapp.csrs-scrs.nrcan-rncan.gc.ca/CSRS-PPP/service";

/// What this program calls itself to the service.
const PROGRAM: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

const LANGUAGE: &str = "en";

/// What stands for an email address when no mail is wanted.
const NO_EMAIL: &str = "dummy_email";

/// Between the parts of a submission.  No RINEX line starts with it.
const BOUNDARY: &str = "----gps-survey-7d1f0c5a93e84b26";

const UPLOAD_MOST: Duration = Duration::from_mins(10);
const DOWNLOAD_MOST: Duration = Duration::from_mins(5);

/// The largest archive of results taken, in bytes.
const ARCHIVE_MOST: u64 = 1 << 28;

/// The longest key taken for one, in characters.
const KEY_MOST: usize = 128;

/// How much of an unexpected answer to show, in characters.
const SHOWN_MOST: usize = 500;

/// The statuses from which a server's own failures start.
const SERVER_FAILURE: u16 = 500;

/// What went wrong between here and the service.
#[derive(Debug, Error)]
pub(crate) enum ServiceError {
    #[error("cannot reach CSRS-PPP: {0}")]
    Unreachable(Box<ureq::Error>),
    #[error("CSRS-PPP answered with HTTP status {0}: {1}")]
    Status(u16, String),
    #[error("CSRS-PPP refused the file: {0}")]
    Refused(String),
    #[error("CSRS-PPP gave no key for the results, but: {0}")]
    NoKey(String),
    #[error("CSRS-PPP finished without a file of results")]
    NoFile,
}

impl ServiceError {
    /// Whether asking again may do better.
    pub(crate) const fn may_pass(&self) -> bool {
        match self {
            Self::Unreachable(_) => true,
            Self::Status(status, _) => *status >= SERVER_FAILURE,
            Self::Refused(_) | Self::NoKey(_) | Self::NoFile => false,
        }
    }
}

impl From<ureq::Error> for ServiceError {
    fn from(error: ureq::Error) -> Self {
        Self::Unreachable(Box::new(error))
    }
}

/// What the service calls a submission by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key(String);

impl Key {
    /// `None` for a text that is no key, such as a page of HTML.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let good = (1..=KEY_MOST).contains(&text.len())
            && text.chars().all(|c| c.is_ascii_graphic() && c != '<');
        good.then(|| Self(text.to_owned()))
    }
}

impl Display for Key {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The service at an address.
#[derive(Debug)]
pub(crate) struct Service {
    agent: Agent,
    address: String,
}

impl Service {
    pub(crate) fn new(address: &str) -> Self {
        let agent = Agent::config_builder()
            .user_agent(PROGRAM)
            .https_only(address.starts_with("https:"))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            address: address.to_owned(),
        }
    }

    /// Asks whether the service is there, which submits nothing.
    pub(crate) fn greet(&self) -> Result<(), ServiceError> {
        let answer = self
            .agent
            .get(format!("{}/submit", self.address))
            .config()
            .timeout_global(Some(DOWNLOAD_MOST))
            .build()
            .call()?;
        good(answer).map(drop)
    }

    /// Submits a RINEX file as static, in ITRF.  After any error but
    /// [`ServiceError::Refused`] it may have been taken all the same.
    pub(crate) fn submit(
        &self,
        account: &Account,
        name: &str,
        rinex: &[u8],
    ) -> Result<Key, ServiceError> {
        let answer = self
            .agent
            .post(format!("{}/submit", self.address))
            .config()
            .timeout_global(Some(UPLOAD_MOST))
            .build()
            .header("Accept", "text/plain")
            .content_type(format!("multipart/form-data; boundary={BOUNDARY}"))
            .send(&form(account, name, rinex)[..])?;
        let text = good(answer)?.body_mut().read_to_string()?;
        if text.contains("Error") {
            return Err(ServiceError::Refused(shown(&text)));
        }
        Key::parse(&text).ok_or_else(|| ServiceError::NoKey(shown(&text)))
    }

    /// The archive of a submission's results, or `None` while it is not
    /// ready.
    pub(crate) fn results(&self, key: &Key) -> Result<Option<Vec<u8>>, ServiceError> {
        let answer = self
            .agent
            .get(format!("{}/results/file", self.address))
            .config()
            .timeout_global(Some(DOWNLOAD_MOST))
            .build()
            .query("id", &key.0)
            .query("lang", LANGUAGE)
            .call()?;
        let mut answer = good(answer)?;
        let done = answer
            .headers()
            .get("Status")
            .is_some_and(|status| status.as_bytes().eq_ignore_ascii_case(b"done"));
        if !done {
            return Ok(None);
        }
        if !answer.headers().contains_key("Content-Disposition") {
            return Err(ServiceError::NoFile);
        }
        let archive = answer
            .body_mut()
            .with_config()
            .limit(ARCHIVE_MOST)
            .read_to_vec()?;
        Ok(Some(archive))
    }
}

/// An answer, if its status is one of success.
fn good(mut answer: Response<Body>) -> Result<Response<Body>, ServiceError> {
    if answer.status().is_success() {
        return Ok(answer);
    }
    let text = answer.body_mut().read_to_string().unwrap_or_default();
    Err(ServiceError::Status(answer.status().as_u16(), shown(&text)))
}

/// The start of an answer, on one line.
fn shown(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(SHOWN_MOST).collect()
}

/// The form `PPPdirect` sends.  It has no field for "Contribute to
/// passive control maintenance", so neither has this.
fn form(account: &Account, name: &str, rinex: &[u8]) -> Vec<u8> {
    let fields = [
        ("ppp_access", env!("CARGO_PKG_NAME")),
        ("cmd_process_type", "std"),
        ("sysref", "ITRF"),
        ("nad83_epoch", "CURR"),
        ("process_type", "Static"),
        ("language", LANGUAGE),
        ("user_name", &account.user_name),
        ("return_email", account.email.as_deref().unwrap_or(NO_EMAIL)),
        ("v_datum", "cgvd2013"),
    ];
    let head: String = fields
        .iter()
        .map(|(key, value)| {
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            )
        })
        .collect();
    let file = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"rfile_upload\"; \
         filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!("\r\n--{BOUNDARY}--\r\n");
    [head.as_bytes(), file.as_bytes(), rinex, tail.as_bytes()].concat()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Key, Service, ServiceError};
    use crate::account::Account;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};

    /// An answer with a status line's end, more headers and a body.
    pub(crate) fn answer(status: &str, headers: &str, body: &str) -> String {
        let length = body.len();
        format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
        )
    }

    /// The results, once done.
    pub(crate) fn done(body: &str) -> String {
        let headers = "Status: done\r\nContent-Disposition: attachment; filename=\"o.zip\"\r\n";
        answer("200 OK", headers, body)
    }

    fn take(connection: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let text = String::from_utf8_lossy(&request).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|length| length.parse().unwrap())
                    })
                    .unwrap_or(0);
                if body.len() >= length {
                    return text;
                }
            }
            let count = connection.read(&mut buffer).unwrap();
            assert!(count > 0, "a request cut short");
            request.extend_from_slice(&buffer[..count]);
        }
    }

    /// A service that gives these answers in turn, and then the requests
    /// it had.
    pub(crate) fn serve(answers: Vec<String>) -> (Service, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let service = Service::new(&format!("http://{}", listener.local_addr().unwrap()));
        let requests = thread::spawn(move || {
            answers
                .iter()
                .map(|answer| {
                    let (mut connection, _) = listener.accept().unwrap();
                    let request = take(&mut connection);
                    connection.write_all(answer.as_bytes()).unwrap();
                    request
                })
                .collect()
        });
        (service, requests)
    }

    fn submit(answer: String) -> (Result<Key, ServiceError>, String) {
        let (service, requests) = serve(vec![answer]);
        let account = Account {
            user_name: "someone".into(),
            email: None,
        };
        let result = service.submit(&account, "survey.26O", b"RINEX\n");
        (result, requests.join().unwrap().remove(0))
    }

    #[test]
    fn a_submission_is_the_form_and_gives_a_key() {
        let (key, request) = submit(answer("200 OK", "", "abc-123\n"));
        assert_eq!(key.unwrap(), Key("abc-123".into()));
        assert!(request.starts_with("POST /submit HTTP/1.1\r\n"));
        for (name, value) in [
            ("sysref", "ITRF"),
            ("process_type", "Static"),
            ("user_name", "someone"),
            ("return_email", "dummy_email"),
        ] {
            assert!(request.contains(&format!("name=\"{name}\"\r\n\r\n{value}\r\n--")));
        }
        assert!(request.contains("filename=\"survey.26O\"\r\n"));
        assert!(request.contains("\r\n\r\nRINEX\n\r\n--"));
        assert!(request.ends_with("--\r\n"));
    }

    #[test]
    fn an_answer_that_is_no_key_is_an_error() {
        let result = |status, body| submit(answer(status, "", body)).0;
        assert!(matches!(
            result("200 OK", "Error: unknown user"),
            Err(ServiceError::Refused(text)) if text == "Error: unknown user"
        ));
        for page in ["<html>", "please log in", ""] {
            assert!(matches!(
                result("200 OK", page),
                Err(ServiceError::NoKey(_))
            ));
        }
        assert!(matches!(
            result("403 Forbidden", "no"),
            Err(ServiceError::Status(403, _))
        ));
    }

    #[test]
    fn results_come_only_when_done() {
        let (service, requests) = serve(vec![
            answer("200 OK", "Status: processing\r\n", "x"),
            done("PK"),
            answer("200 OK", "Status: done\r\n", ""),
        ]);
        let key = Key("a&b".into());
        assert_eq!(service.results(&key).unwrap(), None);
        assert_eq!(service.results(&key).unwrap(), Some(b"PK".to_vec()));
        assert!(matches!(service.results(&key), Err(ServiceError::NoFile)));
        let requests = requests.join().unwrap();
        assert!(requests[0].starts_with("GET /results/file?id=a%26b&lang=en HTTP/1.1\r\n"));
    }
}
