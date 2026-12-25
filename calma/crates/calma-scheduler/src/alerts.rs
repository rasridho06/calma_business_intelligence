//! Sends alerts to webhooks and Slack (`Spec 03 FR-13`, `FR-16`, `FR-17`).
//!
//! A destination is a URL that a person typed in, so every attempt resolves the
//! host itself, checks each address, and connects only to those addresses. No
//! error text contains the URL, an address, or the answer of the receiver
//! (`NFR-3`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use calma_core::{ApiError, EncryptedSecret, ErrorCode, HostAllowlist, SecretCipher, SecretString};
use calma_store::{AlertDestination, AlertRepo, AlertResult, DueAlert, MAX_ALERT_ATTEMPTS};
use futures_util::future::join_all;
use hmac::{Hmac, Mac};
use jiff::{SignedDuration, Timestamp};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, CONTENT_TYPE, RETRY_AFTER};
use reqwest::Url;
use sha2::Sha256;
use tokio::sync::watch;

use crate::{format_time, POLL_INTERVAL};

const TIMEOUT: Duration = Duration::from_secs(15);
/// Seconds to wait after attempt 1, 2, … (`FR-16`).
const RETRY_DELAYS: [i64; 5] = [5, 5 * 60, 30 * 60, 2 * 3600, 5 * 3600];
const MAX_RETRY_AFTER_SECS: i64 = 3600;
const SLACK_HOST: &str = "hooks.slack.com";
const NOT_ALLOWED: &str = "destination not allowed";

/// IPv4 ranges that are not public (IANA special-purpose registry).
static RESERVED_V4: LazyLock<HostAllowlist> = LazyLock::new(|| {
    HostAllowlist::parse(
        "0.0.0.0/8,10.0.0.0/8,100.64.0.0/10,127.0.0.0/8,169.254.0.0/16,172.16.0.0/12,\
         192.0.0.0/24,192.0.2.0/24,192.88.99.0/24,192.168.0.0/16,198.18.0.0/15,\
         198.51.100.0/24,203.0.113.0/24,224.0.0.0/3",
    )
    .expect("the networks are valid")
});
/// Of IPv6 only `2000::/3` is public. These parts of it are reserved, or carry
/// an IPv4 address in a tunnel (Teredo, 6to4).
static RESERVED_V6: LazyLock<HostAllowlist> = LazyLock::new(|| {
    HostAllowlist::parse("2001::/23,2001:db8::/32,2002::/16,3fff::/20")
        .expect("the networks are valid")
});

/// The IPv4 address inside an IPv4-mapped or NAT64 address, or the address.
fn unwrap_v4(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) if v6.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0] => {
            let [.., a, b, c, d] = v6.octets();
            Ipv4Addr::new(a, b, c, d).into()
        }
        ip => ip,
    }
}

fn is_public(ip: IpAddr) -> bool {
    match unwrap_v4(ip) {
        IpAddr::V4(v4) => !RESERVED_V4.allows_ip(v4.into()),
        IpAddr::V6(v6) => v6.segments()[0] & 0xe000 == 0x2000 && !RESERVED_V6.allows_ip(v6.into()),
    }
}

struct SystemDns;

impl Resolve for SystemDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let addresses: Vec<_> = found.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Gives the HTTP client only the addresses that were checked.
struct Checked(Vec<IpAddr>);

impl Resolve for Checked {
    fn resolve(&self, _: Name) -> Resolving {
        // Port 0 stands for the port of the URL.
        let addresses: Vec<_> = self.0.iter().map(|ip| SocketAddr::new(*ip, 0)).collect();
        Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
    }
}

/// Why one attempt failed.
#[derive(Debug, PartialEq, Eq)]
pub struct SendError {
    pub message: String,
    /// Trying again cannot help.
    permanent: bool,
    retry_after: Option<i64>,
}

impl From<&str> for SendError {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_string(),
            permanent: false,
            retry_after: None,
        }
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(400, ErrorCode::ValidationError, message.into())
}

/// The key of a webhook. Tools also write it with the prefix `whsec_`.
fn signing_key(secret: &str) -> Option<Vec<u8>> {
    let key = BASE64.decode(secret.strip_prefix("whsec_").unwrap_or(secret));
    key.ok().filter(|key| (24..=64).contains(&key.len()))
}

/// Encrypts, checks, and sends. Shared by the delivery loop and the API.
#[derive(Clone)]
pub struct AlertSender {
    cipher: Arc<SecretCipher>,
    allowlist: Option<HostAllowlist>,
    dns: Arc<dyn Resolve>,
}

impl AlertSender {
    /// `allowlist` holds the hosts that may be private or use plain HTTP.
    pub fn new(cipher: Arc<SecretCipher>, allowlist: Option<HostAllowlist>) -> Self {
        Self {
            cipher,
            allowlist,
            dns: Arc::new(SystemDns),
        }
    }

    /// Replaces the name lookup, for tests.
    pub fn with_dns(mut self, dns: Arc<dyn Resolve>) -> Self {
        self.dns = dns;
        self
    }

    fn is_listed(&self, host: &str) -> bool {
        self.allowlist
            .as_ref()
            .is_some_and(|list| list.allows_host(host))
    }

    fn may_connect(&self, ip: IpAddr) -> bool {
        is_public(ip)
            || self
                .allowlist
                .as_ref()
                .is_some_and(|list| list.allows_ip(ip) || list.allows_ip(unwrap_v4(ip)))
    }

    /// The host of a URL, without the brackets of an IPv6 address. Checks
    /// everything that needs no name lookup.
    fn check_url(&self, url: &Url) -> Result<String, SendError> {
        let host = url.host_str().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let scheme_ok = match url.scheme() {
            "https" => true,
            "http" => self.is_listed(host),
            _ => false,
        };
        let address_ok = host.parse().map_or(true, |ip| self.may_connect(ip));
        if host.is_empty() || !scheme_ok || !address_ok {
            return Err(NOT_ALLOWED.into());
        }
        Ok(host.to_string())
    }

    /// Checks and encrypts the URL of a destination (`FR-13`).
    pub fn set_url(&self, destination: &mut AlertDestination, url: &str) -> Result<(), ApiError> {
        let url = Url::parse(url.trim()).map_err(|_| invalid("url must be a complete URL"))?;
        if destination.kind == "slack" && url.host_str() != Some(SLACK_HOST) {
            return Err(invalid(format!(
                "the host of a Slack url must be {SLACK_HOST}"
            )));
        }
        destination.url_host = self
            .check_url(&url)
            .map_err(|err| invalid(format!("url: {}", err.message)))?;
        let secret = self.cipher.encrypt(&destination.id, url.as_str())?;
        destination.url_ciphertext = secret.ciphertext;
        destination.url_nonce = secret.nonce.to_vec();
        Ok(())
    }

    /// Checks and encrypts the signing secret of a webhook (`FR-13`).
    pub fn set_secret(
        &self,
        destination: &mut AlertDestination,
        secret: &str,
    ) -> Result<(), ApiError> {
        let secret = secret.trim();
        if signing_key(secret).is_none() {
            return Err(invalid(
                "signingSecret must be 24 to 64 random bytes in base64",
            ));
        }
        let secret = self.cipher.encrypt(&secret_aad(&destination.id), secret)?;
        destination.secret_ciphertext = Some(secret.ciphertext);
        destination.secret_nonce = Some(secret.nonce.to_vec());
        Ok(())
    }

    fn decrypt(
        &self,
        aad: &str,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<SecretString, SendError> {
        let unreadable = || SendError {
            permanent: true,
            ..SendError::from("SECRET_DECRYPTION_FAILED")
        };
        let secret = EncryptedSecret {
            ciphertext: ciphertext.to_vec(),
            nonce: nonce.try_into().map_err(|_| unreadable())?,
            key_id: String::new(),
        };
        self.cipher.decrypt(aad, &secret).map_err(|_| unreadable())
    }

    /// Makes one attempt. `id` is the same for every attempt of one alert.
    pub async fn send(
        &self,
        destination: &AlertDestination,
        id: &str,
        body: &str,
        now: Timestamp,
    ) -> Result<(), SendError> {
        tokio::time::timeout(TIMEOUT, self.attempt(destination, id, body, now))
            .await
            .unwrap_or_else(|_| Err("no answer within 15 seconds".into()))
    }

    async fn attempt(
        &self,
        d: &AlertDestination,
        id: &str,
        body: &str,
        now: Timestamp,
    ) -> Result<(), SendError> {
        let url = self.decrypt(&d.id, &d.url_ciphertext, &d.url_nonce)?;
        let url = Url::parse(url.expose()).map_err(|_| NOT_ALLOWED)?;
        let host = self.check_url(&url)?;
        let addresses = self.checked_addresses(&host).await?;

        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(Checked(addresses)))
            .user_agent("Calma")
            .build()
            .map_err(|_| "the HTTP client could not start")?;
        let mut request = client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        if let (Some(ciphertext), Some(nonce)) = (&d.secret_ciphertext, &d.secret_nonce) {
            let secret = self.decrypt(&secret_aad(&d.id), ciphertext, nonce)?;
            let key = signing_key(secret.expose()).ok_or("the signing secret is invalid")?;
            let time = now.as_second();
            request = request
                .header("webhook-id", id)
                .header("webhook-timestamp", time)
                .header("webhook-signature", sign(&key, id, time, body));
        }
        // The text of a request error contains the URL.
        let response = request.send().await.map_err(|err| {
            SendError::from(if err.is_connect() {
                "the connection failed"
            } else {
                "the request failed"
            })
        })?;
        if response.status().is_success() {
            return Ok(());
        }
        Err(SendError {
            retry_after: retry_after(response.headers(), now),
            ..SendError::from(format!("HTTP {}", response.status().as_u16()).as_str())
        })
    }

    /// Rejects a host if any of its addresses is not allowed, unless the name
    /// itself is on the list.
    async fn checked_addresses(&self, host: &str) -> Result<Vec<IpAddr>, SendError> {
        if let Ok(ip) = host.parse() {
            return Ok(vec![ip]); // `check_url` checked it
        }
        let name = host.parse::<Name>().map_err(|_| NOT_ALLOWED)?;
        let unknown = "the host name could not be resolved";
        let found = self.dns.resolve(name).await.map_err(|_| unknown)?;
        let addresses: Vec<IpAddr> = found.map(|address| address.ip()).collect();
        if addresses.is_empty() {
            return Err(unknown.into());
        }
        if !self.is_listed(host) && !addresses.iter().all(|ip| self.may_connect(*ip)) {
            return Err(NOT_ALLOWED.into());
        }
        Ok(addresses)
    }
}

/// Differs from the one of the URL, so that the two cannot be swapped.
fn secret_aad(id: &str) -> String {
    format!("{id}:signing-secret")
}

/// The value of `webhook-signature` (Standard Webhooks).
fn sign(key: &[u8], id: &str, time: i64, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(format!("{id}.{time}.{body}").as_bytes());
    format!("v1,{}", BASE64.encode(mac.finalize().into_bytes()))
}

/// Seconds until the receiver wants the next attempt: a number or a date.
fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<i64> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let seconds = value.parse().ok().or_else(|| {
        let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
        Some(at.as_second() - now.as_second())
    })?;
    Some(seconds.clamp(0, MAX_RETRY_AFTER_SECS))
}

/// Delivers the alerts that `ScheduleRepo::advance_fire` created.
pub struct AlertWorker<S> {
    store: Arc<S>,
    sender: AlertSender,
}

impl<S: AlertRepo + Send + Sync + 'static> AlertWorker<S> {
    pub fn new(store: Arc<S>, sender: AlertSender) -> Self {
        Self { store, sender }
    }

    /// Runs until `shutdown` becomes `true`. An attempt that this interrupts is
    /// repeated with the same ID after the next start.
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() {
            let turn = async {
                self.tick(Timestamp::now()).await;
                tokio::time::sleep(POLL_INTERVAL).await;
            };
            tokio::select! {
                biased;
                changed = shutdown.changed() => if changed.is_err() { break },
                () = turn => {}
            }
        }
    }

    /// One loop: delete old deliveries, then send everything that is due.
    pub async fn tick(&self, now: Timestamp) {
        let time = format_time(now);
        if let Err(err) = self.store.delete_old_alerts(&time).await {
            tracing::warn!(error = %err, "failed to delete old alerts");
        }
        match self.store.claim_due_alerts(&time).await {
            Ok(alerts) => {
                join_all(alerts.iter().map(|alert| self.deliver(alert, now))).await;
            }
            Err(err) => tracing::warn!(error = %err, "failed to read the due alerts"),
        }
    }

    async fn deliver(&self, alert: &DueAlert, now: Timestamp) {
        let started = Instant::now();
        let sent = self
            .sender
            .send(&alert.destination, &alert.id, &alert.payload_json, now)
            .await;
        let elapsed = SignedDuration::try_from(started.elapsed()).unwrap_or_default();
        let now = now + elapsed;
        let result = match sent {
            Ok(()) => AlertResult::Sent,
            Err(err) => {
                tracing::warn!(
                    delivery_id = %alert.id,
                    attempt = alert.attempt,
                    error = %err.message,
                    "failed to send an alert"
                );
                after_failure(err, alert.attempt, now)
            }
        };
        let finished = self
            .store
            .finish_alert_attempt(&alert.id, alert.attempt, &result, &format_time(now))
            .await;
        if let Err(err) = finished {
            tracing::warn!(delivery_id = %alert.id, error = %err, "failed to save an alert result");
        }
    }
}

fn after_failure(err: SendError, attempt: i64, now: Timestamp) -> AlertResult {
    let error = err.message;
    if err.permanent || attempt >= MAX_ALERT_ATTEMPTS {
        return AlertResult::Failed { error };
    }
    let delay = RETRY_DELAYS[(attempt - 1) as usize].max(err.retry_after.unwrap_or(0));
    AlertResult::Retry {
        error,
        at: format_time(now + SignedDuration::from_secs(delay)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender(allowlist: Option<&str>) -> AlertSender {
        AlertSender::new(
            Arc::new(SecretCipher::from_key_bytes([7; 32])),
            allowlist.map(|raw| HostAllowlist::parse(raw).unwrap()),
        )
    }

    #[test]
    fn only_public_addresses_are_public() {
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "169.254.169.254",
            "172.31.255.255",
            "192.0.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::7f00:1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::a00:1",
            "2001::1",
            "2001:db8::1",
            "2002:a00:1::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "223.255.255.255",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2606:4700:4700::1111",
            "2a00:1450:4001::1",
        ] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn urls_are_checked_before_they_are_saved() {
        let allowed = |list: Option<&str>, url: &str| {
            sender(list).check_url(&Url::parse(url).unwrap()).is_ok()
        };
        for url in [
            "http://example.com",
            "https://127.0.0.1",
            "https://169.254.169.254",
            "https://100.100.100.200",
            "https://[::ffff:10.0.0.1]",
            "https://[::1]:8443/x",
            // Other spellings of 127.0.0.1.
            "https://2130706433",
            "https://0x7f.1",
            "https://0177.0.0.1",
            "ftp://example.com",
            "file:///etc/passwd",
        ] {
            assert!(!allowed(None, url), "{url}");
        }
        assert!(allowed(None, "https://example.com/hook?x=1"));
        assert!(allowed(None, "https://1.1.1.1/hook"));

        let list = Some("10.0.0.0/8,hooks.internal");
        assert!(allowed(list, "http://10.1.2.3:9000/hook"));
        assert!(allowed(list, "https://[::ffff:10.0.0.1]"));
        assert!(allowed(list, "http://hooks.internal"));
        assert!(!allowed(list, "http://example.com"));
        assert!(!allowed(list, "https://192.168.0.1"));
    }

    /// The example of the Standard Webhooks specification.
    #[test]
    fn the_signature_matches_the_standard() {
        let key = signing_key("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
        assert_eq!(
            sign(
                &key,
                "msg_p5jXN8AQM9LWM0D4loKWxJek",
                1_614_265_330,
                r#"{"test": 2432232314}"#
            ),
            "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE="
        );
        assert!(signing_key(&BASE64.encode([1; 23])).is_none());
        assert!(signing_key(&BASE64.encode([1; 65])).is_none());
        assert!(signing_key("not base64!").is_none());
    }

    #[test]
    fn retry_after_is_a_number_or_a_date_and_at_most_an_hour() {
        let now: Timestamp = "2027-01-04T00:00:00Z".parse().unwrap();
        for (value, expected) in [
            ("120", Some(120)),
            ("7200", Some(3600)),
            ("-5", Some(0)),
            ("Mon, 04 Jan 2027 00:10:00 GMT", Some(600)),
            ("Sun, 03 Jan 2027 00:00:00 GMT", Some(0)),
            ("soon", None),
        ] {
            let headers = HeaderMap::from_iter([(RETRY_AFTER, value.parse().unwrap())]);
            assert_eq!(retry_after(&headers, now), expected, "{value}");
        }
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
    }
}
