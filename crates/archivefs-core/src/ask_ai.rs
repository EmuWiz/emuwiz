//! Optional "Ask Wizzy (AI)": one advice-only question to a local
//! OpenAI-compatible provider the person has saved under Settings > AI
//! Providers. Nothing here changes games, saves or settings, and nothing is sent
//! until the person has seen the redacted text and pressed Send.
//!
//! The text is redacted with [`AiRedactor`] before it leaves this module's
//! prompt builder. Free text can still hold things the redactor does not know
//! about, which is why the person sees exactly what will be sent first.
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::daedalus::redact_ai::AiRedactor;

/// How long one request may take in total. The reply is capped at 500 tokens and
/// the local model writes 25-50 tokens a second (slower while it is also busy),
/// so a normal answer needs up to about 20 s. 45 s leaves room for that and
/// still stops a model that is stuck behind other work. The page shows the
/// built-in answers first and offers Cancel while waiting.
pub const TIMEOUT: Duration = Duration::from_secs(45);
/// How long to wait to reach the model at all. A model that is switched off
/// refuses at once; this only bounds a computer that does not answer.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Shown when nothing is listening at the saved address.
pub const NOT_RUNNING: &str =
    "The AI helper is not running right now. Mr Wizzy's built-in answers still work.";
/// Shown when the model is reached but does not answer in time.
pub const BUSY: &str =
    "The AI helper is busy or slow, so I stopped waiting. Mr Wizzy's built-in answers still work.";
/// The label that always accompanies an AI answer.
pub const LABEL: &str = "AI advice: check before acting";
/// Replies larger than this are refused.
const MAX_REPLY_BYTES: u64 = 256 * 1024;
/// Questions are cut to this many characters before they are redacted.
const MAX_QUESTION_CHARS: usize = 600;

const SYSTEM: &str = "You are Mr Wizzy, a friendly helper inside EmuWiz, a retro game \
collection manager. Give short, plain advice for an ordinary person. You can only advise: \
never claim to have changed anything, and never invent menu names. If you are unsure, say so.";

/// A provider the person saved: an OpenAI-compatible address and a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub base_url: String,
    pub model: String,
}

/// The message shown for a provider that is not on the person's own network.
pub const NOT_LOCAL: &str = "This provider is not on your network: not used for Ask Mr Wizzy";

/// True when `base_url` names this computer or a private/LAN address:
/// 127.0.0.0/8, ::1, 10/8, 172.16/12, 192.168/16, fc00::/7, `localhost` or a
/// `*.local` name. Any other host is not local; Ask Wizzy never sends to it.
pub fn is_local_address(base_url: &str) -> bool {
    use std::net::IpAddr;
    let Ok(url) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            // A bare name that happens to be an address is handled above.
            name.parse::<IpAddr>().is_err() && (name == "localhost" || name.ends_with(".local"))
        }
        None => false,
    }
}

/// Anything that can answer one question. The real one is [`OpenAiChat`]; tests
/// use a fake so no model is needed.
pub trait Ask: Send + Sync {
    fn ask(&self, system: &str, prompt: &str) -> Result<String, String>;
}

/// The text that would be sent for `question` on `page`, redacted. Show this to
/// the person before sending.
pub fn redacted_prompt(redactor: &AiRedactor, page: &str, question: &str) -> String {
    let question: String = question.trim().chars().take(MAX_QUESTION_CHARS).collect();
    format!(
        "Page: {}\nQuestion: {}",
        redactor.text(page.trim()),
        redactor.text(&question)
    )
}

/// Runs the request unless `cancel` is already set; a result that arrives after
/// the person cancelled is dropped.
pub fn run(
    provider: &dyn Ask,
    prompt: &str,
    cancel: &AtomicBool,
) -> Option<Result<String, String>> {
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    let result = provider.ask(SYSTEM, prompt);
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    Some(result)
}

/// `POST {base_url}/chat/completions`, no tools, no streaming.
pub struct OpenAiChat(pub Provider);

impl Ask for OpenAiChat {
    fn ask(&self, system: &str, prompt: &str) -> Result<String, String> {
        self.chat(system, prompt, CONNECT_TIMEOUT, TIMEOUT)
    }
}

/// What the person is told when the request itself failed.
fn failure_message(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(which)
            if !matches!(which, ureq::Timeout::Connect | ureq::Timeout::Resolve) =>
        {
            BUSY.into()
        }
        _ => NOT_RUNNING.into(),
    }
}

impl OpenAiChat {
    fn chat(
        &self,
        system: &str,
        prompt: &str,
        connect: Duration,
        total: Duration,
    ) -> Result<String, String> {
        let base = self.0.base_url.trim().trim_end_matches('/');
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err("The AI address must start with http:// or https://".into());
        }
        if !is_local_address(base) {
            return Err(NOT_LOCAL.into());
        }
        let body = serde_json::json!({
            "model": self.0.model,
            "stream": false,
            "max_tokens": 500,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": prompt},
            ],
        });
        let config = crate::http_agent::config(|builder| {
            builder
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_connect(Some(connect))
                .timeout_global(Some(total))
        });
        let agent = config.new_agent();
        let mut response = agent
            .post(&format!("{base}/chat/completions"))
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|error| failure_message(&error))?;
        if !(200..300).contains(&response.status().as_u16()) {
            return Err(format!(
                "The AI service answered with an error ({}).",
                response.status().as_u16()
            ));
        }
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX_REPLY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "The AI answer was cut off.".to_string())?;
        if bytes.len() as u64 > MAX_REPLY_BYTES {
            return Err("The AI answer was too long to show.".into());
        }
        parse_reply(&bytes)
    }
}

fn parse_reply(bytes: &[u8]) -> Result<String, String> {
    let json: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "The AI answer was not readable.".to_string())?;
    json["choices"][0]["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "The AI gave an empty answer.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(port: u16) -> OpenAiChat {
        OpenAiChat(Provider {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            model: "m".into(),
        })
    }

    #[test]
    fn nothing_listening_is_reported_at_once_as_not_running() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let started = std::time::Instant::now();
        let result = provider(port).chat("s", "p", Duration::from_secs(2), Duration::from_secs(5));
        assert_eq!(result, Err(NOT_RUNNING.to_string()));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_model_that_never_answers_is_reported_as_busy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let holder = std::thread::spawn(move || {
            let _held = listener.accept();
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = std::time::Instant::now();
        let result =
            provider(port).chat("s", "p", Duration::from_secs(2), Duration::from_millis(400));
        assert_eq!(result, Err(BUSY.to_string()));
        assert!(started.elapsed() < Duration::from_secs(2));
        holder.join().unwrap();
    }

    struct Fake(Result<String, String>);
    impl Ask for Fake {
        fn ask(&self, _system: &str, _prompt: &str) -> Result<String, String> {
            self.0.clone()
        }
    }

    #[test]
    fn the_prompt_is_redacted_and_bounded() {
        let redactor = AiRedactor::for_current_user();
        let home = std::env::var("HOME").unwrap_or_default();
        let question = format!(
            "my files in {home}/games fail, mail me@example.com {}",
            "x".repeat(2000)
        );
        let prompt = redacted_prompt(&redactor, "Emulators", &question);
        if home.len() > 3 {
            assert!(!prompt.contains(&home));
        }
        assert!(!prompt.contains("me@example.com"));
        assert!(prompt.chars().count() < 800);
        assert!(prompt.starts_with("Page: Emulators"));
    }

    #[test]
    fn a_fake_provider_answers_and_cancel_drops_the_result() {
        let cancel = AtomicBool::new(false);
        let ok = Fake(Ok("try the BIOS page".into()));
        assert_eq!(run(&ok, "q", &cancel), Some(Ok("try the BIOS page".into())));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(run(&ok, "q", &cancel), None);
        let bad = Fake(Err("no".into()));
        cancel.store(false, Ordering::SeqCst);
        assert_eq!(run(&bad, "q", &cancel), Some(Err("no".into())));
    }

    #[test]
    fn replies_are_read_from_the_first_choice_only() {
        let good = br#"{"choices":[{"message":{"content":"  hello  "}}]}"#;
        assert_eq!(parse_reply(good).unwrap(), "hello");
        assert!(parse_reply(br#"{"choices":[]}"#).is_err());
        assert!(parse_reply(b"not json").is_err());
    }

    #[test]
    fn only_loopback_and_lan_addresses_are_local() {
        for ok in [
            "http://127.0.0.1:8080/v1",
            "http://localhost:11434/v1",
            "http://[::1]:8080/v1",
            "http://10.1.2.3/v1",
            "http://172.16.0.5/v1",
            "http://172.31.255.1/v1",
            "http://192.168.1.22:8080/v1",
            "https://bigbrain.local/v1",
        ] {
            assert!(is_local_address(ok), "{ok}");
        }
        for bad in [
            "https://api.example.com/v1",
            "http://8.8.8.8/v1",
            "http://172.32.0.1/v1",
            "http://192.169.1.1/v1",
            "http://localhost.example.com/v1",
            "http://[2001:db8::1]/v1",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(!is_local_address(bad), "{bad}");
        }
    }

    #[test]
    fn a_public_provider_is_refused_without_any_request() {
        let provider = OpenAiChat(Provider {
            base_url: "https://api.example.com/v1".into(),
            model: "m".into(),
        });
        assert_eq!(provider.ask("s", "p").unwrap_err(), NOT_LOCAL);
    }

    #[test]
    fn a_non_http_address_is_refused_without_any_request() {
        let provider = OpenAiChat(Provider {
            base_url: "file:///etc/passwd".into(),
            model: "m".into(),
        });
        assert!(provider.ask("s", "p").unwrap_err().contains("http"));
    }
}
