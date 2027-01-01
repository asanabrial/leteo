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
/// that the sentence after the cut stays.
const PRIVATE_KEY: &str = concat!(
    r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----",
    r"[A-Za-z0-9+/=:,.\s\\-]{0,300}?[A-Za-z0-9+/=]{60,}",
    r"(?:(?:\s|\\[nr])+[A-Za-z0-9+/=]{20,})*",
    r"(?:(?:(?:\s|\\[nr])+[A-Za-z0-9+/=]+){0,3}(?:\s|\\[nr])*",
    r"-----END (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----)?",
);

static KINDS: [Kind; 21] = [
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

/// One credential-shaped value per kind, in the order of the table.
///
/// Assembled here rather than written out: a literal in the source is what
/// secret scanners refuse a push for, and they are right to.
#[cfg(test)]
pub(crate) fn samples() -> Vec<(&'static str, String)> {
    let letters = |count: usize| "aB3dE6gH9k".chars().cycle().take(count).collect::<String>();
    let hex = |count: usize| "0a1b2c3d4e".chars().cycle().take(count).collect::<String>();
    let capitals = |count: usize| "AB2CD3EF4G".chars().cycle().take(count).collect::<String>();
    let values = [
        format!(
            "https://hooks.slack{}/services/T0AB/B0CD/{}",
            ".com",
            letters(24)
        ),
        format!(
            "https://discord{}/api/webhooks/{}/{}",
            ".com",
            "1".repeat(18),
            letters(60)
        ),
        format!(
            "https://acme.webhook{}/webhookb2/{}",
            ".office.com",
            letters(60)
        ),
        format!("xox{}-{}-{}", "b", "1".repeat(12), letters(24)),
        format!("gh{}_{}", "p", letters(36)),
        format!("gl{}-{}", "pat", letters(20)),
        format!("AK{}{}", "IA", capitals(16)),
        format!("AI{}{}", "za", letters(35)),
        format!("sk-{}-api03-{}", "ant", letters(60)),
        format!("sk-{}-{}", "proj", letters(60)),
        format!("sk_{}_{}", "live", letters(24)),
        format!("np{}_{}", "m", letters(36)),
        format!("py{}-AgE{}", "pi", letters(80)),
        format!("h{}_{}", "f", letters(34)),
        format!("S{}.{}.{}", "G", letters(22), letters(43)),
        format!("lin_{}_{}", "api", letters(40)),
        format!("fig{}_{}", "d", letters(40)),
        format!("{}:A{}{}", "1".repeat(10), "A", letters(33)),
        format!("do{}_v1_{}", "p", hex(64)),
        format!(
            "-----BEGIN RSA {k}-----\n{line}\n{line}\n{short}\n-----END RSA {k}-----",
            k = "PRIVATE KEY",
            line = letters(64),
            short = letters(12)
        ),
        format!(
            "ey{}.ey{}.{}",
            letters(20).replacen('a', "J", 1),
            letters(30).replacen('a', "J", 1),
            letters(43)
        ),
    ];
    KINDS.iter().map(|kind| kind.name).zip(values).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_taken_out_and_the_words_around_it_stay() {
        let samples = samples();
        assert_eq!(samples.len(), KINDS.len(), "a kind has no sample");
        for (name, value) in samples {
            let text = format!("alerts go to {value} since March, `{value}`.");
            assert_eq!(kinds_in(&text), [name], "{name}");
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
    /// line of a JSON file with its breaks escaped.
    #[test]
    fn a_private_key_is_taken_out_cut_or_escaped_and_nothing_after_it_is() {
        let line = "aB3dE6gH9k".repeat(7)[..64].to_owned();
        let header = format!("-----BEGIN {}-----", "PRIVATE KEY");
        assert_eq!(
            redact(&format!("{header}\n{line}\n{line}\nthen the log stops")),
            "[REDACTED: private key]\nthen the log stops"
        );
        assert_eq!(
            redact(&format!(
                r#""key": "{header}\n{line}\nAb==\n-----END PRIVATE KEY-----\n", "id": 7"#
            )),
            r#""key": "[REDACTED: private key]\n", "id": 7"#
        );
    }

    /// Every sample is found only because one of its kind's anchors is in it;
    /// an anchor no match contains would switch a kind off in silence.
    #[test]
    fn every_match_contains_an_anchor_of_its_kind() {
        for (kind, (name, value)) in KINDS.iter().zip(samples()) {
            let pattern = Regex::new(kind.pattern).expect("credential regex is valid");
            let found = pattern.find(&value).expect(name).as_str();
            assert!(
                kind.anchors.iter().any(|anchor| found.contains(anchor)),
                "{name}"
            );
        }
    }
}
