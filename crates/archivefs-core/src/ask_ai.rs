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
/// Shown when nothing is listening at the saved address (the connection is
/// refused at once): the person, or a streaming set-up, switched it off.
pub const SWITCHED_OFF: &str =
    "Your local AI is switched off. Mr Wizzy's ordinary help still works without it.";
/// Shown when the saved address gives no answer at all in time.
pub const NO_REPLY: &str =
    "Your local AI did not answer in time. Mr Wizzy's ordinary help still works without it.";
/// Shown for any other way the request could not even start.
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

/// The fixed instruction that goes with every question; shown to the person
/// under Details before anything is sent.
pub const SYSTEM_INSTRUCTION: &str = "You are Mr Wizzy, a friendly helper inside EmuWiz, a retro game \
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
    build_prompt(redactor, page, question, None)
}

/// Like [`redacted_prompt`], with Mr Wizzy's verified facts for this question
/// (plain strings from `facts::grounding`). The facts are redacted and bounded
/// like everything else, and the prompt tells the model to answer only from
/// them or say it does not know. An empty list is still a grounded prompt: the
/// model is told that no fact matched.
pub fn redacted_prompt_with_facts(
    redactor: &AiRedactor,
    page: &str,
    question: &str,
    facts: &[String],
) -> String {
    build_prompt(redactor, page, question, Some(facts))
}

/// At most this many facts go into one prompt, each cut to this many characters.
const MAX_FACTS: usize = 4;
const MAX_FACT_CHARS: usize = 400;
/// The rule that goes with the facts.
const FACTS_RULE: &str = "Answer only from the known facts above. State nothing about EmuWiz, a \
game or a setting that they do not say. If they do not answer the question, reply exactly: \
I don't know that yet.";

fn build_prompt(
    redactor: &AiRedactor,
    page: &str,
    question: &str,
    facts: Option<&[String]>,
) -> String {
    // Redact first, then cut, so a cut can never split an address or an email
    // into a piece the redactor no longer recognises.
    let question: String = redactor
        .text(question.trim())
        .chars()
        .take(MAX_QUESTION_CHARS)
        .collect();
    let head = format!("Page: {}", redactor.text(page.trim()));
    let tail = format!("Question: {question}");
    let Some(facts) = facts else {
        return format!("{head}\n{tail}");
    };
    let lines: Vec<String> = facts
        .iter()
        .map(|fact| fact.trim())
        .filter(|fact| !fact.is_empty())
        .take(MAX_FACTS)
        .map(|fact| {
            // Redact first, then cut, so a cut can never split a private detail
            // into a piece the redactor no longer recognises.
            let safe = redactor.text(fact);
            format!(
                "- {}",
                safe.chars().take(MAX_FACT_CHARS).collect::<String>()
            )
        })
        .collect();
    let block = if lines.is_empty() {
        format!("Known facts: none matched this question.\n{FACTS_RULE}")
    } else {
        format!("Known facts:\n{}\n{FACTS_RULE}", lines.join("\n"))
    };
    format!("{head}\n{block}\n{tail}")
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
    let result = provider.ask(SYSTEM_INSTRUCTION, prompt);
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
        ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => NO_REPLY.into(),
        ureq::Error::Timeout(_) => BUSY.into(),
        ureq::Error::ConnectionFailed => SWITCHED_OFF.into(),
        ureq::Error::Io(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => SWITCHED_OFF.into(),
            _ => NOT_RUNNING.into(),
        },
        _ => NOT_RUNNING.into(),
    }
}

/// What the person is told when the AI answered with an error status. A 400 or
/// 404 usually means the saved model name is not one the server has.
fn status_message(status: u16) -> String {
    if matches!(status, 400 | 404) {
        format!(
            "The AI service answered with an error ({status}). The model name saved in AI settings may not exist there."
        )
    } else {
        format!("The AI service answered with an error ({status}).")
    }
}

/// Whether the saved address answers at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Up,
    /// Nothing is listening: the connection is refused.
    Off,
    /// The address did not answer in time.
    NoAnswer,
}

/// The saved address without any login, path or query: safe to show under
/// Details. Never includes a key.
#[must_use]
pub fn display_address(base_url: &str) -> String {
    let Ok(url) = url::Url::parse(base_url.trim()) else {
        return String::new();
    };
    match (url.host_str(), url.port_or_known_default()) {
        (Some(host), Some(port)) => format!("{}://{host}:{port}", url.scheme()),
        _ => String::new(),
    }
}

/// A quiet look at whether anything listens at a local address: connection
/// attempts only, no request, bounded by `wait` in total. Call it off the
/// window thread. A name can have several addresses (IPv6 first, say) and the
/// real request tries them all, so the look does too. An address that is not
/// local is never contacted and reads as `Off`.
#[must_use]
pub fn probe(base_url: &str, wait: Duration) -> Reach {
    use std::net::ToSocketAddrs;
    if !is_local_address(base_url) {
        return Reach::Off;
    }
    let Ok(url) = url::Url::parse(base_url.trim()) else {
        return Reach::Off;
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return Reach::Off;
    };
    let Ok(addresses) = (host.trim_matches(['[', ']']), port).to_socket_addrs() else {
        return Reach::Off;
    };
    probe_addresses(&addresses.collect::<Vec<_>>(), wait)
}

/// Tries each address in turn within `wait` in total, each with an equal share
/// of the time left (so a first address that silently drops the connection
/// cannot use it all): `Up` as soon as one answers, `NoAnswer` when none did and
/// one ran out of time, else `Off`.
fn probe_addresses(addresses: &[std::net::SocketAddr], wait: Duration) -> Reach {
    probe_with(addresses, wait, |address, share| {
        std::net::TcpStream::connect_timeout(address, share).map(|_| ())
    })
}

fn probe_with(
    addresses: &[std::net::SocketAddr],
    wait: Duration,
    connect: impl Fn(&std::net::SocketAddr, Duration) -> std::io::Result<()>,
) -> Reach {
    let deadline = std::time::Instant::now() + wait;
    let mut timed_out = false;
    for (index, address) in addresses.iter().enumerate() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            timed_out = true;
            break;
        }
        let remaining = u32::try_from(addresses.len() - index).unwrap_or(u32::MAX);
        match connect(address, left / remaining) {
            Ok(()) => return Reach::Up,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => timed_out = true,
            Err(_) => {}
        }
    }
    if timed_out {
        Reach::NoAnswer
    } else {
        Reach::Off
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
            // A short piece of advice needs no hidden reasoning, which would
            // use up the token limit before any answer. Servers that do not
            // know the option ignore it.
            "chat_template_kwargs": {"enable_thinking": false},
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
            return Err(status_message(response.status().as_u16()));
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

/// Shown when the model produced no usable text.
pub const NO_ANSWER: &str = "The AI gave no usable answer. Mr Wizzy's built-in answers still work.";
/// Shown when the model used up its room before it got to an answer.
pub const RAN_OUT: &str =
    "The AI ran out of room before it gave an answer. Mr Wizzy's built-in answers still work.";
/// Added after an answer that was stopped at the length limit.
pub const CUT_SHORT: &str = "(The answer was cut short.)";

/// The answer text without any reasoning. Reasoning normally arrives in a
/// separate field that is never read, but some servers leave it in the text
/// between think tags; it is removed here and never shown.
fn without_reasoning(text: &str) -> String {
    let mut rest = text;
    let mut out = String::new();
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            // Reasoning that never finished: nothing after it is an answer.
            None => return out.trim().to_string(),
        }
    }
    out.push_str(rest);
    // A closing tag with no opening one: everything before it was reasoning.
    match out.rfind("</think>") {
        Some(end) => out[end + "</think>".len()..].trim().to_string(),
        None => out.trim().to_string(),
    }
}

fn parse_reply(bytes: &[u8]) -> Result<String, String> {
    let json: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "The AI answer was not readable.".to_string())?;
    let choice = &json["choices"][0];
    let text = without_reasoning(choice["message"]["content"].as_str().unwrap_or(""));
    let cut_short = choice["finish_reason"].as_str() == Some("length");
    if text.is_empty() {
        return Err(if cut_short { RAN_OUT } else { NO_ANSWER }.to_string());
    }
    Ok(if cut_short {
        format!("{text}\n\n{CUT_SHORT}")
    } else {
        text
    })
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
        assert_eq!(result, Err(SWITCHED_OFF.to_string()));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn an_error_answer_names_the_status_and_hints_at_the_model() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let result = provider(port).chat("s", "p", Duration::from_secs(2), Duration::from_secs(5));
        let message = result.unwrap_err();
        assert!(message.contains("(404)"), "{message}");
        assert!(message.contains("model"), "{message}");
        server.join().unwrap();
        assert!(!status_message(500).contains("model"));
    }

    #[test]
    fn the_quiet_look_follows_the_ai_off_and_back_on() {
        // A real listener answers "up". "Off" and "back on" are the same
        // address refusing and then accepting, answered by the connect step
        // itself: closing a real port and expecting silence is not safe, since
        // a test running alongside can take that port in between.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = format!("http://127.0.0.1:{}/v1", address.port());
        assert_eq!(probe(&url, Duration::from_secs(1)), Reach::Up);
        let wait = Duration::from_secs(1);
        let refused = |_: &std::net::SocketAddr, _: Duration| -> std::io::Result<()> {
            Err(std::io::ErrorKind::ConnectionRefused.into())
        };
        assert_eq!(probe_with(&[address], wait, refused), Reach::Off);
        let accepted = |_: &std::net::SocketAddr, _: Duration| -> std::io::Result<()> { Ok(()) };
        assert_eq!(probe_with(&[address], wait, accepted), Reach::Up);
    }

    #[test]
    fn a_name_with_two_addresses_is_up_when_only_the_second_answers() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open_address = open.local_addr().unwrap();
        assert_eq!(
            probe_addresses(&[closed, open_address], Duration::from_secs(1)),
            Reach::Up
        );
        assert_eq!(
            probe_addresses(&[closed], Duration::from_secs(1)),
            Reach::Off
        );
        assert_eq!(probe_addresses(&[], Duration::from_secs(1)), Reach::Off);
    }

    #[test]
    fn a_first_address_that_drops_the_connection_cannot_use_all_the_time() {
        use std::net::SocketAddr;
        let first: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let second: SocketAddr = "127.0.0.1:2".parse().unwrap();
        let shares = std::sync::Mutex::new(Vec::new());
        let wait = Duration::from_secs(2);
        let reach = probe_with(&[first, second], wait, |address, share| {
            shares.lock().unwrap().push(share);
            if *address == first {
                Err(std::io::ErrorKind::TimedOut.into())
            } else {
                Ok(())
            }
        });
        assert_eq!(reach, Reach::Up);
        let shares = shares.into_inner().unwrap();
        // The first address was given half, so the second still had its turn.
        assert!(shares[0] <= wait / 2, "{shares:?}");
        assert!(
            shares[1] >= wait / 2 - Duration::from_millis(200),
            "{shares:?}"
        );
    }

    #[test]
    fn the_quiet_look_never_contacts_a_public_address() {
        assert_eq!(
            probe("https://api.example.com/v1", Duration::from_millis(200)),
            Reach::Off
        );
    }

    #[test]
    fn the_address_shown_under_details_has_no_login_or_path() {
        assert_eq!(
            // Built in pieces so no source line looks like a login in a URL.
            display_address(&format!("http://{}{}@192.168.1.5:8080/v1?k=1", "me", ":x")),
            "http://192.168.1.5:8080"
        );
        assert_eq!(display_address("not a url"), "");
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

    /// A fake model that records the prompt it was sent and answers as a model
    /// that obeys the rule would.
    struct Recorder(std::sync::Mutex<Vec<String>>);
    impl Ask for Recorder {
        fn ask(&self, _system: &str, prompt: &str) -> Result<String, String> {
            self.0.lock().unwrap().push(prompt.to_string());
            Ok(if prompt.contains("none matched") {
                "I don't know that yet.".into()
            } else {
                "Use Set up on the Emulators page.".into()
            })
        }
    }

    #[test]
    fn facts_are_redacted_bounded_and_come_with_the_answer_only_from_them_rule() {
        let redactor = AiRedactor::for_current_user();
        let home = std::env::var("HOME").unwrap_or_default();
        let facts = vec![
            format!("Saves live in {home}/saves, mail me@example.com (docs/A.md)"),
            "  ".to_string(),
            "y".repeat(3000),
            "Second fact (docs/B.md)".to_string(),
            "Third (docs/C.md)".to_string(),
            "Fourth (docs/D.md)".to_string(),
            "Fifth must be left out (docs/E.md)".to_string(),
        ];
        let prompt = redacted_prompt_with_facts(&redactor, "Emulators", "where are saves?", &facts);
        if home.len() > 3 {
            assert!(!prompt.contains(&home));
        }
        assert!(!prompt.contains("me@example.com"));
        assert!(prompt.starts_with("Page: Emulators\nKnown facts:\n- "));
        assert!(prompt.contains("Answer only from the known facts above."));
        assert!(prompt.ends_with("Question: where are saves?"));
        assert_eq!(prompt.matches("\n- ").count(), MAX_FACTS);
        assert!(!prompt.contains("Fifth"));
        assert!(!prompt.contains(&"y".repeat(MAX_FACT_CHARS + 1)));
    }

    #[test]
    fn no_matching_fact_means_the_model_is_told_to_say_it_does_not_know() {
        let redactor = AiRedactor::for_current_user();
        let prompt =
            redacted_prompt_with_facts(&redactor, "Emulators", "why is the sky blue?", &[]);
        assert!(prompt.contains("none matched"));
        assert!(prompt.contains("I don't know that yet"));
        let fake = Recorder(Default::default());
        let cancel = AtomicBool::new(false);
        let reply = run(&fake, &prompt, &cancel).unwrap().unwrap();
        assert_eq!(reply, "I don't know that yet.");
        // The prompt that reached the model is exactly the one the person saw.
        assert_eq!(fake.0.lock().unwrap().as_slice(), [prompt]);
    }

    #[test]
    fn the_plain_prompt_has_no_facts_block() {
        let redactor = AiRedactor::for_current_user();
        let prompt = redacted_prompt(&redactor, "Emulators", "hello");
        assert_eq!(prompt, "Page: Emulators\nQuestion: hello");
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

    fn reply(content: &str, finish: &str, reasoning: &str) -> Vec<u8> {
        serde_json::json!({"choices": [{
            "finish_reason": finish,
            "message": {"content": content, "reasoning_content": reasoning},
        }]})
        .to_string()
        .into_bytes()
    }

    #[test]
    fn a_reply_with_only_reasoning_gives_no_answer_and_never_shows_it() {
        let body = reply("", "stop", "secret chain of thought");
        assert_eq!(parse_reply(&body), Err(NO_ANSWER.to_string()));
        let body = reply("  ", "stop", "");
        assert_eq!(parse_reply(&body), Err(NO_ANSWER.to_string()));
    }

    #[test]
    fn running_out_of_room_before_an_answer_is_said_plainly() {
        let body = reply("", "length", "still thinking");
        assert_eq!(parse_reply(&body), Err(RAN_OUT.to_string()));
        let body = reply("<think>endless", "length", "");
        assert_eq!(parse_reply(&body), Err(RAN_OUT.to_string()));
    }

    #[test]
    fn an_answer_stopped_at_the_limit_is_marked_as_cut_short() {
        let body = reply("Open Emulators and pick the system", "length", "");
        let text = parse_reply(&body).unwrap();
        assert!(text.starts_with("Open Emulators and pick the system"));
        assert!(text.ends_with(CUT_SHORT));
        let whole = parse_reply(&reply("All done.", "stop", "")).unwrap();
        assert_eq!(whole, "All done.");
    }

    #[test]
    fn reasoning_left_in_the_text_is_removed() {
        for (content, want) in [
            ("<think>plan it</think>Use Set up.", "Use Set up."),
            ("Hi. <think>aside</think> Use Set up.", "Hi.  Use Set up."),
            ("plan it</think>\nUse Set up.", "Use Set up."),
        ] {
            let body = reply(content, "stop", "");
            assert_eq!(parse_reply(&body).unwrap(), want, "{content}");
        }
        let only = reply("<think>just thinking</think>", "stop", "");
        assert_eq!(parse_reply(&only), Err(NO_ANSWER.to_string()));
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
    fn an_email_or_address_across_the_cut_is_never_left_partly_visible() {
        let redactor = AiRedactor::default();
        let filler = "a ".repeat(MAX_QUESTION_CHARS / 2 - 4);
        let email = format!("{filler}write to person@example.com now");
        let prompt = redacted_prompt(&redactor, "p", &email);
        assert!(!prompt.contains("person@"), "{prompt}");
        assert!(!prompt.contains("@exam"), "{prompt}");
        let ip = format!("{filler}the box is 192.168.100.200 today");
        let prompt = redacted_prompt(&redactor, "p", &ip);
        assert!(!prompt.contains("192.168"), "{prompt}");
        assert!(!prompt.contains("100.200"), "{prompt}");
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
