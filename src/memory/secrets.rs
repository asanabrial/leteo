//! Credentials a provider made recognisable, and taking them out of a text.
//!
//! `<private>` keeps a secret out of the store when whoever writes it thinks of
//! the tag. An agent saved a Slack webhook address without it, and eight months
//! later it was still there in clear text, in every backup since.
//!
//! Only shapes that carry a provider's own prefix are here. `password=`,
//! `token=`, `Bearer …` and `user:password@host` are left out on purpose: in
//! one real store 15 of the 23 distinct addresses with a password were visibly
//! examples and others were local development databases. Redacting those would
//! damage notes somebody wrote to be read.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

/// One kind of credential.
struct Kind {
    /// What the redaction and the reply call it.
    name: &'static str,
    /// Text one of which every match contains.
    ///
    /// Looked for before the pattern is compiled. A prompt hook is a process
    /// that lives for milliseconds, and compiling every pattern to read a
    /// sentence with no credential in it would be most of its work.
    anchors: &'static [&'static str],
    pattern: &'static str,
    compiled: OnceLock<Regex>,
}

const fn kind(name: &'static str, anchors: &'static [&'static str], pattern: &'static str) -> Kind {
    Kind {
        name,
        anchors,
        pattern,
        compiled: OnceLock::new(),
    }
}

/// A private key has to carry key material: a note that only names the header
/// line is not one. A block cut before its end is still a key, so the closing
/// line is optional, and without it only whole lines of material are taken, so
/// that the sentence after the cut stays. A line break may be escaped any number
/// of times: a key inside JSON inside a log has two backslashes before its `n`,
/// and reading only one of them took out the first line and kept the rest.
const PRIVATE_KEY: &str = concat!(
    r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----",
    r"[A-Za-z0-9+/=:,.\s\\-]{0,300}?[A-Za-z0-9+/=]{60,}",
    r"(?:(?:\s|\\+[nr])+[A-Za-z0-9+/=]{20,})*",
    r"(?:(?:(?:\s|\\+[nr])+[A-Za-z0-9+/=]+){0,3}(?:\s|\\+[nr])*",
    r"-----END (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----)?",
);

static KINDS: [Kind; 22] = [
    kind(
        "Slack webhook",
        &["hooks.slack"],
        r"(?:https?://)?hooks\.slack(?:-gov)?\.com/(?:services|workflows|triggers)/[A-Za-z0-9/_+-]{20,}",
    ),
    kind(
        "Discord webhook",
        &["/webhooks/"],
        r"(?:https?://)?(?:[a-z]+\.)?discord(?:app)?\.com/api/(?:v[0-9]+/)?webhooks/[0-9]{10,}/[A-Za-z0-9_-]{40,}",
    ),
    kind(
        "Teams webhook",
        &[".webhook.office.com"],
        r"(?:https?://)?[A-Za-z0-9-]+\.webhook\.office\.com/webhookb2/[A-Za-z0-9@/_-]{40,}",
    ),
    kind(
        "Slack token",
        &["xox", "xapp-"],
        r"\b(?:xox[abeoprs]-[0-9]+-[A-Za-z0-9-]{10,}|xapp-[0-9]-[A-Za-z0-9-]{20,})",
    ),
    kind(
        "GitHub token",
        &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
        r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{60,})",
    ),
    kind("GitLab token", &["glpat-"], r"\bglpat-[A-Za-z0-9_.-]{20,}"),
    kind(
        "AWS access key",
        &["AKIA", "ASIA"],
        r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
    ),
    kind(
        "Google credential",
        &["AIza", "GOCSPX-", "ya29."],
        r"\b(?:AIza[A-Za-z0-9_-]{35}|GOCSPX-[A-Za-z0-9_-]{20,}|ya29\.[A-Za-z0-9_-]{20,})",
    ),
    kind(
        "Anthropic key",
        &["sk-ant-"],
        r"\bsk-ant-[a-z0-9]+-[A-Za-z0-9_-]{20,}",
    ),
    kind(
        "OpenAI key",
        &["sk-proj-", "sk-svcacct-", "sk-admin-", "T3BlbkFJ"],
        r"\bsk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{40,}|[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20})",
    ),
    kind(
        "Stripe key",
        &["k_live_", "whsec_"],
        r"\b(?:[sr]k_live_[A-Za-z0-9]{16,}|whsec_[A-Za-z0-9+/=]{24,})",
    ),
    kind("npm token", &["npm_"], r"\bnpm_[A-Za-z0-9]{36}\b"),
    kind("PyPI token", &["pypi-AgE"], r"\bpypi-AgE[A-Za-z0-9_-]{50,}"),
    kind("Hugging Face token", &["hf_"], r"\bhf_[A-Za-z0-9]{30,}"),
    kind(
        "SendGrid key",
        &["SG."],
        r"\bSG\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{40,}",
    ),
    kind(
        "Linear key",
        &["lin_api_", "lin_oauth_"],
        r"\blin_(?:api|oauth)_[A-Za-z0-9]{30,}",
    ),
    kind("Figma token", &["figd_"], r"\bfigd_[A-Za-z0-9_-]{20,}"),
    kind(
        "Telegram bot token",
        &[":AA"],
        r"\b[0-9]{8,10}:AA[A-Za-z0-9_-]{33}",
    ),
    kind(
        "DigitalOcean token",
        &["_v1_"],
        r"\bdo[opr]_v1_[a-f0-9]{64}\b",
    ),
    kind(
        "Docker token",
        &["dckr_"],
        r"\bdckr_(?:pat|oat)_[A-Za-z0-9_-]{20,}",
    ),
    kind("private key", &["PRIVATE KEY"], PRIVATE_KEY),
    kind(
        "signed JWT",
        &["eyJ"],
        r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{20,}",
    ),
];

impl Kind {
    /// The pattern, when the text could hold this kind at all.
    fn within(&self, text: &str) -> Option<&Regex> {
        self.anchors
            .iter()
            .any(|anchor| text.contains(anchor))
            .then(|| {
                self.compiled
                    .get_or_init(|| Regex::new(self.pattern).expect("credential regex is valid"))
            })
    }
}

/// `text` with every known credential replaced by `[REDACTED: <kind>]`.
///
/// The kind stays because the rest of the memory is usually about it: "the
/// alerts go to this webhook" is still worth reading, and says what to ask for.
pub fn redact(text: &str) -> Cow<'_, str> {
    let mut kept = Cow::Borrowed(text);
    for kind in &KINDS {
        let replaced = match kind.within(&kept) {
            Some(pattern) if pattern.is_match(&kept) => pattern
                .replace_all(&kept, format!("[REDACTED: {}]", kind.name))
                .into_owned(),
            _ => continue,
        };
        kept = Cow::Owned(replaced);
    }
    kept
}

/// The kinds of credential `text` holds, each once. Never the values.
pub fn kinds_in(text: &str) -> Vec<&'static str> {
    KINDS
        .iter()
        .filter(|kind| {
            kind.within(text)
                .is_some_and(|pattern| pattern.is_match(text))
        })
        .map(|kind| kind.name)
        .collect()
}

/// Credential-shaped values: at least one for every prefix a kind recognises.
///
/// Assembled here rather than written out: a literal in the source is what
/// secret scanners refuse a push for, and they are right to.
#[cfg(test)]
pub(crate) fn samples() -> Vec<(&'static str, String)> {
    let run = |of: &str, count: usize| of.chars().cycle().take(count).collect::<String>();
    let letters = |count| run("aB3dE6gH9k", count);
    let digits = |count| run("1234567890", count);
    let after = |kind: &'static str, prefixes: &[&str], length: usize| {
        prefixes
            .iter()
            .map(|prefix| (kind, format!("{prefix}{}", letters(length))))
            .collect::<Vec<_>>()
    };
    let key_line = letters(64);
    let jwt_part = |count| format!("ey{}{}", "J", letters(count));
    let mut all = Vec::new();
    all.extend(after(
        "Slack webhook",
        &[
            "https://hooks.slack.com/services/T0AB/B0CD/",
            "https://hooks.slack.com/workflows/T0AB/A0CD/1/",
            "https://hooks.slack.com/triggers/T0AB/1/",
            "https://hooks.slack-gov.com/services/T0AB/B0CD/",
            "hooks.slack.com/services/T0AB/B0CD/",
        ],
        24,
    ));
    for host in [
        "discord.com/api",
        "discordapp.com/api",
        "ptb.discord.com/api/v10",
    ] {
        all.push((
            "Discord webhook",
            format!("https://{host}/webhooks/{}/{}", digits(18), letters(60)),
        ));
    }
    all.extend(after(
        "Teams webhook",
        &["https://acme.webhook.office.com/webhookb2/"],
        60,
    ));
    for letter in ["a", "b", "e", "o", "p", "r", "s"] {
        all.push((
            "Slack token",
            format!("xox{letter}-{}-{}", digits(12), letters(24)),
        ));
    }
    all.extend(after("Slack token", &["xapp-1-"], 40));
    all.extend(after(
        "GitHub token",
        &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"],
        36,
    ));
    all.extend(after("GitHub token", &["github_pat_"], 82));
    all.extend(after("GitLab token", &["glpat-"], 20));
    for prefix in ["AKIA", "ASIA"] {
        all.push((
            "AWS access key",
            format!("{prefix}{}", run("AB2CD3EF4G", 16)),
        ));
    }
    all.extend(after(
        "Google credential",
        &["AIza", "GOCSPX-", "ya29."],
        35,
    ));
    all.extend(after(
        "Anthropic key",
        &["sk-ant-api03-", "sk-ant-oat01-"],
        60,
    ));
    all.extend(after(
        "OpenAI key",
        &["sk-proj-", "sk-svcacct-", "sk-admin-"],
        60,
    ));
    all.push((
        "OpenAI key",
        format!("sk-{}T3Blbk{}{}", letters(20), "FJ", letters(20)),
    ));
    all.extend(after("Stripe key", &["sk_live_", "rk_live_", "whsec_"], 32));
    all.extend(after("npm token", &["npm_"], 36));
    all.extend(after("PyPI token", &["pypi-AgE"], 80));
    all.extend(after("Hugging Face token", &["hf_"], 34));
    all.push((
        "SendGrid key",
        format!("SG.{}.{}", letters(22), letters(43)),
    ));
    all.extend(after("Linear key", &["lin_api_", "lin_oauth_"], 40));
    all.extend(after("Figma token", &["figd_"], 40));
    all.push((
        "Telegram bot token",
        format!("{}:AA{}", digits(10), letters(33)),
    ));
    for letter in ["p", "o", "r"] {
        all.push((
            "DigitalOcean token",
            format!("do{letter}_v1_{}", run("0a1b2c3d4e", 64)),
        ));
    }
    all.extend(after("Docker token", &["dckr_pat_", "dckr_oat_"], 27));
    for of in ["", "RSA ", "ENCRYPTED ", "OPENSSH "] {
        all.push((
            "private key",
            format!(
                "-----BEGIN {of}{k}-----\n{key_line}\n{key_line}\nAb3=\n-----END {of}{k}-----",
                k = "PRIVATE KEY"
            ),
        ));
    }
    all.push((
        "private key",
        format!(
            "-----BEGIN PGP {k} BLOCK-----\n\n{key_line}\n{key_line}\nAb3=\n=x9Zk\n-----END PGP {k} BLOCK-----",
            k = "PRIVATE KEY"
        ),
    ));
    all.push((
        "signed JWT",
        format!("{}.{}.{}", jwt_part(20), jwt_part(30), letters(43)),
    ));
    all
}

/// One value of the kind called `name`.
#[cfg(test)]
pub(crate) fn sample(name: &str) -> String {
    samples()
        .into_iter()
        .find(|(kind, _)| *kind == name)
        .expect("a sample of every kind")
        .1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_taken_out_and_the_words_around_it_stay() {
        for (name, value) in samples() {
            let text = format!("alerts go to {value} since March, `{value}`.");
            assert_eq!(kinds_in(&text), [name], "{value}");
            let kept = redact(&text);
            assert_eq!(
                kept,
                format!("alerts go to [REDACTED: {name}] since March, `[REDACTED: {name}]`.")
            );
            assert_eq!(redact(&kept), kept, "{name} is redacted again");
        }
    }

    /// What a technical note says about credentials without holding one.
    #[test]
    fn a_text_about_credentials_is_kept_as_written() {
        for kept in [
            "POST to https://hooks.slack.com/services/ with a JSON body",
            "the ghp_ and github_pat_ prefixes, and ghp_xxxx in the docs",
            "AKIA and ASIA are the two prefixes; AKIAFOO is too short",
            "read -----BEGIN PRIVATE KEY----- and stop at -----END PRIVATE KEY-----",
            "-----BEGIN PUBLIC KEY-----\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n-----END PUBLIC KEY-----",
            "commit 6d7f1e640ee6445e3bde27914a3c06354e9dccd6 fixed it",
            "session e78fe460-4b23-4f1e-8178-e6ff00263cb8",
            "password=hunter2 in the fixture, Authorization: Bearer <token>",
            "postgres://postgres:postgres@localhost:5432/app",
            "the sk-proj- prefix, and task-proj-with-a-very-long-kebab-case-name-that-goes-on",
            "eyJhbGciOiJIUzI1NiJ9 is a header on its own",
            "npm_config_registry and hf_hub_download",
        ] {
            assert_eq!(redact(kept), kept);
            assert!(kinds_in(kept).is_empty(), "{kept}");
        }
    }

    /// A key pasted from a cut log is still a key, and so is one on a single
    /// line of a JSON file, or of JSON inside JSON, with its breaks escaped.
    #[test]
    fn a_private_key_is_taken_out_cut_or_escaped_and_nothing_after_it_is() {
        let line = "aB3dE6gH9k".repeat(7)[..64].to_owned();
        let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
        assert_eq!(
            redact(&format!("{header}\n{line}\n{line}\nthen the log stops")),
            "[REDACTED: private key]\nthen the log stops"
        );
        for br in [r"\n", r"\\n", r"\r\n", r"\\\\n"] {
            assert_eq!(
                redact(&format!(
                    "key: {header}{br}{line}{br}{line}{br}Ab=={br}-----END PRIVATE KEY-----{br}, id: 7"
                )),
                format!("key: [REDACTED: private key]{br}, id: 7"),
                "breaks written as {br}"
            );
        }
    }

    /// Every anchor is there for a prefix the pattern accepts, and every match
    /// contains one. An anchor that is missing or misspelled switches part of a
    /// kind off and nothing else would say so.
    #[test]
    fn every_anchor_has_a_sample_and_every_sample_an_anchor() {
        let samples = samples();
        for kind in &KINDS {
            let pattern = Regex::new(kind.pattern).expect("credential regex is valid");
            let found: Vec<String> = samples
                .iter()
                .filter(|(name, _)| *name == kind.name)
                .map(|(name, value)| pattern.find(value).expect(name).as_str().to_owned())
                .collect();
            for value in &found {
                assert!(
                    kind.anchors.iter().any(|anchor| value.contains(anchor)),
                    "{} has no anchor for {value}",
                    kind.name
                );
            }
            for anchor in kind.anchors {
                assert!(
                    found.iter().any(|value| value.contains(anchor)),
                    "{} has no sample with {anchor}",
                    kind.name
                );
            }
        }
    }
}
