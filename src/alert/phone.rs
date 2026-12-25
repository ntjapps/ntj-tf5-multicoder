//! Sends a message to a server that speaks the format of ntfy (https://ntfy.sh), which shows it on a phone.

use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use rustls::crypto::CryptoProvider;
use ureq::http::Uri;
use ureq::tls::TlsConfig;
use ureq::{Agent, Error};

use super::judge::{Level, Message};

const SERVER: &str = "https://ntfy.sh";
/// For one attempt, from the name lookup to the answer.
const TIME_LIMIT: Duration = Duration::from_secs(15);

/// The address, if messages may be sent there; otherwise what is wrong with it.
pub fn check(address: &str) -> Result<Uri, &'static str> {
    const FORM: &str = "Enter an address such as https://ntfy.sh/your-topic.";
    let uri: Uri = address.trim().parse().map_err(|_| FORM)?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else { return Err(FORM) };
    // Before an "@" is a name for the server, which is easily taken for the server itself.
    if authority.as_str().contains('@') || authority.host().is_empty() || uri.path().trim_matches('/').is_empty() {
        return Err(FORM);
    }
    match scheme {
        "https" => Ok(uri),
        "http" if is_local(authority.host()) => Ok(uri),
        "http" => Err("Use https. Without the s, only addresses in your own network are allowed."),
        _ => Err(FORM),
    }
}

/// A computer that is surely in the local network. Other names are not asked for: the answer could change.
fn is_local(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match host.parse() {
        Ok(IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => ip == Ipv6Addr::LOCALHOST || ip.is_unique_local() || ip.is_unicast_link_local(),
        Err(_) => host == "localhost" || host.ends_with(".local"),
    }
}

/// An address that nobody guesses, on the server of `current` if that is a good one.
pub fn random_address(current: &str) -> Option<String> {
    const LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let server = check(current).ok().and_then(|uri| Some(format!("{}://{}", uri.scheme_str()?, uri.authority()?)));
    let mut bytes = [0; 20];
    provider().secure_random.fill(&mut bytes).ok()?;
    let topic: String = bytes.iter().map(|byte| char::from(LETTERS[usize::from(byte % 32)])).collect();
    Some(format!("{}/tf5-{topic}", server.as_deref().unwrap_or(SERVER)))
}

// Deprecated for lacking what protects against the computers of a far future: nobody will care about these messages then.
#[allow(deprecated)]
fn provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Tries once. An error is in words for the user, without the address.
pub fn send(address: &str, message: &Message, age: Duration) -> Result<(), String> {
    let uri = check(address).map_err(|why| why.trim_end_matches('.'))?;
    let tls = TlsConfig::builder().unversioned_rustls_crypto_provider(Arc::new(provider())).build();
    let agent: Agent = Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(TIME_LIMIT))
        .http_status_as_error(false)
        // One could lead out of the local network, or from https to http.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .build()
        .into();
    let text = match age.as_secs() / 60 {
        0 => message.text.to_owned(),
        minutes => format!("{} ({minutes} min ago)", message.text),
    };
    let priority = if message.level == Level::Alarm { "5" } else { "3" };
    let answer = agent
        .post(uri)
        .header("Title", message.title())
        .header("Priority", priority)
        .content_type("text/plain; charset=utf-8")
        .send(text)
        .map_err(|error| words(&error))?;
    let code = answer.status();
    if code.is_success() { Ok(()) } else { Err(format!("the server answered with error {}", code.as_u16())) }
}

fn words(error: &Error) -> String {
    let words = match error {
        Error::HostNotFound => "the server was not found. Is there internet?",
        Error::Timeout(_) => "the server did not answer in time",
        Error::Tls(_) | Error::Rustls(_) => "the server has no valid certificate",
        Error::Io(io) if io.get_ref().is_some_and(|inner| inner.is::<rustls::Error>()) => {
            "the server has no valid certificate"
        }
        Error::Io(_) | Error::ConnectionFailed => "there is no connection to the server",
        _ => "the server was not understood",
    };
    words.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_leaves_the_local_network() {
        for good in [
            "https://ntfy.sh/topic",
            " https://ntfy.example.org:8443/sub/topic ",
            "http://192.168.1.20/topic",
            "http://10.0.0.2:8080/topic",
            "http://localhost/topic",
            "http://nas.local/topic",
            "http://[fe80::1]/topic",
        ] {
            assert!(check(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "topic",
            "ntfy.sh/topic",
            "https://ntfy.sh",
            "https://ntfy.sh/",
            "https:///topic",
            "ftp://192.168.1.20/topic",
            "http://ntfy.sh/topic",
            "http://8.8.8.8/topic",
            "http://172.32.0.1/topic",
            "http://192.168.1.20.example.org/topic",
            "http://192.168.1.20@example.org/topic",
            "http://local/topic",
            "http://[2001:db8::1]/topic",
            "https://ntfy.sh/a topic",
            "https://ntfy.sh@example.org/topic",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_random_address_is_a_good_one_and_never_the_same() {
        let one = random_address("").unwrap();
        assert!(one.starts_with("https://ntfy.sh/tf5-") && one.len() == 40, "{one}");
        assert!(check(&one).is_ok());
        assert_ne!(random_address(""), Some(one));
        let own = random_address("http://192.168.1.20:8080/old").unwrap();
        assert!(own.starts_with("http://192.168.1.20:8080/tf5-"), "{own}");
    }
}
