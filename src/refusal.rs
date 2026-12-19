//! The one vocabulary of refusal words, and the [`Outcome`] that carries a word with its layer
//! and evidence (PROTOCOL.md §8). Every method of protocol 26 can refuse with any word of
//! [`ALL`]. The server decides what each `(layer, word)` does; a program only states it.

use serde::{Deserialize, Serialize};

use crate::wire::Kind;
use crate::wire::capacity::{Account, vendor_opt};

pub use crate::classify::{
    Unreachable, classify, context_sizes, http_status, retry_after, unreachable,
};

/// Each word: its const, its [`Word`] variant, the [`Layer`] and [`Handed`] that it says when the
/// program gives no other, and whether it is a word of protocol 26 or of 23, 24 and 25 alone.
macro_rules! vocabulary {
    (
        26: $( $(#[$doc:meta])* $variant:ident = $name:ident $text:literal, $layer:ident, $handed:ident; )*
        23: $( $(#[$doc23:meta])* $variant23:ident = $name23:ident $text23:literal, $layer23:ident; )*
    ) => {
        $( $(#[$doc])* pub const $name: &str = $text; )*
        $( $(#[$doc23])* pub const $name23: &str = $text23; )*

        /// Every word of protocol 26, valid on every method.
        pub const ALL: &[&str] = &[$($name),*];

        /// The words of protocol 23, which 24 and 25 keep, that 26 does not have. A program that
        /// picked 23, 24 or 25 still says them, and they decode as their own [`Word`]. From 26 on
        /// they decode as [`Word::Unknown`].
        pub const ONLY_23: &[&str] = &[$($name23),*];

        /// A refusal word. A word that the reader does not know is [`Word::Unknown`], never an
        /// error and never another word.
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub enum Word {
            $( $(#[$doc])* $variant, )*
            $( $(#[$doc23])* $variant23, )*
            /// A word that this crate does not know, verbatim. Its layer is `unknown`, and it
            /// reaches the person.
            Unknown(String),
        }

        impl Word {
            /// The word on the wire.
            pub fn as_str(&self) -> &str {
                match self {
                    $( Self::$variant => $name, )*
                    $( Self::$variant23 => $name23, )*
                    Self::Unknown(text) => text,
                }
            }

            /// The word `text`, as a program that picked `protocol` means it.
            pub fn read(text: &str, protocol: u32) -> Self {
                Self::known(text, protocol).unwrap_or_else(|| Self::Unknown(text.to_owned()))
            }

            /// The word `text` where it is one of `protocol`.
            fn known(text: &str, protocol: u32) -> Option<Self> {
                Some(match text {
                    $( $name => Self::$variant, )*
                    $( $name23 if protocol < crate::OUTCOMES => Self::$variant23, )*
                    _ => return None,
                })
            }

            /// The layer that the word says where its program names no other.
            pub fn layer(&self) -> Layer {
                match self {
                    $( Self::$variant => Layer::$layer, )*
                    $( Self::$variant23 => Layer::$layer23, )*
                    Self::Unknown(_) => Layer::Unknown,
                }
            }

            /// Whether the words went in, where its program says no other.
            pub fn handed(&self) -> Handed {
                match self {
                    $( Self::$variant => Handed::$handed, )*
                    _ => Handed::No,
                }
            }

            /// Whether protocol 26 has the word.
            fn of_25(&self) -> bool {
                matches!(self, $( Self::$variant )|*)
            }
        }
    };
}

vocabulary! {
    26:
    /// An account's allowance is used up for now.
    Limited = LIMITED "limited", Account, No;
    /// The provider is down or overloaded (a 503, a 529).
    Unavailable = UNAVAILABLE "unavailable", Provider, No;
    /// The harness is not signed in to its account.
    SignedOut = SIGNED_OUT "signed-out", Harness, No;
    /// A picked model is not on the list of the harness on this machine.
    ModelMissing = MODEL_MISSING "model-missing", Harness, No;
    /// The harness cannot apply a pick of model or thinking.
    SelectionUnsupported = SELECTION_UNSUPPORTED "selection-unsupported", Person, No;
    /// The harness does not do the act that was asked (`fork`, `hand`).
    ActUnsupported = ACT_UNSUPPORTED "act-unsupported", Person, No;
    /// The harness is not on the machine.
    NoBinary = NO_BINARY "no-binary", Harness, No;
    /// The harness is older than the driver's `minimum`.
    HarnessOutdated = HARNESS_OUTDATED "harness-outdated", Harness, No;
    /// The process did not start, and no other word says why.
    StartFailed = START_FAILED "start-failed", Harness, No;
    /// The conversation is over its model's context, and no turn of it runs again.
    ContextFull = CONTEXT_FULL "context-full", Session, No;
    /// The model refused the request itself.
    RefusedRequest = REFUSED_REQUEST "refused-request", Session, No;
    /// A policy refused the request: the request's matter, not the account's allowance.
    PolicyRefused = POLICY_REFUSED "policy-refused", Session, No;
    /// The store of the harness has no such conversation. Only a lookup in that store says it.
    Gone = GONE "gone", Session, No;
    /// The place that the work runs in does not exist now: the conversation's folder, or a
    /// host.
    NoPlace = NO_PLACE "no-place", Session, No;
    /// Someone holds the conversation; `evidence.holder` says who.
    Busy = BUSY "busy", Session, No;
    /// A door did not accept a connection, or the whole line, in time.
    NoDoor = NO_DOOR "no-door", Harness, No;
    /// The door accepted the words and did not send an answer.
    NoAnswer = NO_ANSWER "no-answer", Harness, Maybe;
    /// A stop did not end what ran: something still runs.
    NotStopped = NOT_STOPPED "not-stopped", Harness, No;
    /// A stop named a say, but the turn that runs did not start from that say, or the
    /// program could not tell. The program stopped nothing.
    OtherTurn = OTHER_TURN "other-turn", Harness, No;
    /// The harness refuses a folder that its person did not trust.
    Untrusted = UNTRUSTED "untrusted", Harness, No;
    /// The other side cannot be reached.
    Offline = OFFLINE "offline", Harness, Maybe;
    /// The runtime is older than what the server needs.
    Outdated = OUTDATED "outdated", Steery, No;
    /// Steery's own fault.
    Fault = FAULT "fault", Steery, No;
    /// A failure that the program cannot classify; its harness's line is `evidence.line`. It
    /// differs from [`Word::Unknown`], a word that the reader does not know.
    Unclassified = UNCLASSIFIED "unclassified", Unknown, No;

    23:
    /// A live writer is in the conversation (23; 26 says `busy`).
    HarnessBusy = HARNESS_BUSY "harness-busy", Session;
    /// The store of the harness has no conversation with this id (23; 26 says `gone`).
    NotFound = NOT_FOUND "not-found", Session;
    /// A writer that the runtime did not start is in the conversation, and it has no door
    /// (23; 26 says `busy`).
    Held = HELD "held", Session;
    /// The turn ended, and its harness did not name a conversation (23).
    NoSession = NO_SESSION "no-session", Harness;
    /// Any other reason (23).
    Refused = REFUSED "refused", Unknown;
}

impl Word {
    /// The words of 23 that stand for this word, nearest first. Each 26 word that 23 also has
    /// stands for itself.
    fn stand_ins_23(&self) -> &[&'static str] {
        match self {
            Self::Limited => &[LIMITED],
            Self::Unavailable => &[LIMITED, OFFLINE],
            Self::SignedOut => &[SIGNED_OUT],
            Self::ModelMissing => &[MODEL_MISSING],
            Self::SelectionUnsupported | Self::ActUnsupported => &[SELECTION_UNSUPPORTED],
            Self::NoBinary => &[NO_BINARY],
            Self::HarnessOutdated | Self::StartFailed | Self::ContextFull => &[START_FAILED],
            Self::Gone => &[NOT_FOUND],
            Self::NoPlace => &[NO_PLACE, NOT_FOUND],
            Self::Busy => &[HARNESS_BUSY, HELD],
            Self::NoDoor => &[NO_DOOR],
            Self::NoAnswer => &[NO_ANSWER],
            Self::NotStopped => &[NOT_STOPPED],
            Self::OtherTurn => &[OTHER_TURN],
            Self::Untrusted => &[UNTRUSTED],
            Self::Offline => &[OFFLINE],
            Self::HarnessBusy => &[HARNESS_BUSY],
            Self::NotFound => &[NOT_FOUND],
            Self::Held => &[HELD],
            Self::NoSession => &[NO_SESSION],
            Self::Refused => &[REFUSED],
            Self::RefusedRequest
            | Self::PolicyRefused
            | Self::Outdated
            | Self::Fault
            | Self::Unclassified
            | Self::Unknown(_) => &[],
        }
    }

    /// The word as a program that picked 23, 24 or 25 says it, as a refusal of a method whose 23
    /// words are `refuses` ([`crate::method::Method::REFUSES`]): the nearest word of 23 that the
    /// method lists, else the method's catch-all ([`catch_all_23`]). A driver never chooses a
    /// word by its pick. Where `refuses` is none (no request of the protocol), the nearest
    /// word of 23, else `refused`.
    pub fn said_in_23(&self, refuses: Option<&[&str]>) -> &'static str {
        let stand_ins = self.stand_ins_23();
        match refuses {
            Some(refuses) => stand_ins
                .iter()
                .find(|word| refuses.contains(word))
                .copied()
                .unwrap_or_else(|| catch_all_23(refuses)),
            None => stand_ins.first().copied().unwrap_or(REFUSED),
        }
    }

    /// The word as a program that picked 26 says it: a word of 23 alone goes out as an unknown
    /// word, never as the 26 word that replaced it.
    fn said_in_25(&self) -> Self {
        if self.of_25() {
            self.clone()
        } else {
            Self::Unknown(self.as_str().to_owned())
        }
    }
}

/// The catch-all of a method of 23 whose words are `refuses`: `start-failed` where it lists
/// it, else `refused`.
pub fn catch_all_23(refuses: &[&str]) -> &'static str {
    if refuses.contains(&START_FAILED) {
        START_FAILED
    } else {
        REFUSED
    }
}

impl std::fmt::Display for Word {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Word {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// A word in an [`Outcome`] reads as protocol 26 reads it: the outcome is a shape of 26 alone.
impl<'de> Deserialize<'de> for Word {
    fn deserialize<D: serde::Deserializer<'de>>(given: D) -> Result<Self, D::Error> {
        let text = String::deserialize(given)?;
        Ok(match Self::known(&text, crate::OUTCOMES) {
            Some(word) => word,
            None => Self::Unknown(text),
        })
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Word {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Word".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "A refusal word. Any string: a word that the reader does not know reads as unknown.",
            "examples": ALL,
        })
    }
}

/// Whose matter an outcome is: what the server holds or asks because of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The harness on this machine: its binary, sign-in, model or door.
    Harness,
    /// The model provider as a whole.
    Provider,
    /// One account at the vendor.
    Account,
    /// The conversation itself.
    Session,
    /// The machine or its host. Only an adapter and the runtime say it.
    Machine,
    /// What the person asked.
    Person,
    /// Steery's own runtime. Only the runtime says it.
    Steery,
    /// A short-lived connection or stream cut between two sides.
    Transport,
    /// Nobody can tell.
    Unknown,
}

/// Whether the words of an act went in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Handed {
    /// Nothing went in.
    No,
    /// They possibly went in: look (`receipt/find`) before any retry.
    Maybe,
    /// They went in.
    Yes,
}

/// Who holds a conversation that is `busy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BusyHolder {
    /// A person is at it.
    Person,
    /// A turn that Steery started.
    Steery,
    /// A job that nobody owns: stuck.
    Orphan,
    /// The program cannot tell.
    Unknown,
}

/// Which backing of a move an outcome is about. A program leaves it absent: the runtime knows
/// what it asked, and says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum About {
    /// The backing that a move replaces.
    Source,
    /// The backing that a move or a birth starts.
    Target,
}

/// The prompt token count and the model token limit from a `context-full` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ContextSizes {
    /// The token count of the prompt.
    pub prompt: u64,
    /// The maximum token count the model allows.
    pub limit: u64,
}

/// What an outcome rests on: the harness's own line, and the typed facts that it named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// One line for a person, at most [`Evidence::LINE_MAX`] characters: the harness's own
    /// words where it said some. A longer line does not decode.
    #[serde(deserialize_with = "line")]
    #[cfg_attr(feature = "schema", schemars(length(max = 600)))]
    pub line: String,
    /// The HTTP status that the vendor answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The vendor's own code for the failure (`rate_limit_error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_code: Option<String>,
    /// When the subject takes work again, where the vendor said. Milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<u64>,
    /// The model vendor, a lowercase token (`anthropic`).
    #[serde(
        default,
        deserialize_with = "vendor_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[a-z0-9-]+$")))]
    pub vendor: Option<String>,
    /// The account that refused, where the harness names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// The vendor's bucket that is used up, as `capacity` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// The vendor's own model id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_model: Option<String>,
    /// Who holds the conversation, for `busy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<BusyHolder>,
    /// Which backing of a move it is about. Only the runtime says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<About>,
    /// The prompt and model token sizes, for `context-full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextSizes>,
}

/// Reads a line of at most [`Evidence::LINE_MAX`] characters.
pub(crate) fn line<'de, D: serde::Deserializer<'de>>(given: D) -> Result<String, D::Error> {
    let line = String::deserialize(given)?;
    if line.chars().nth(Evidence::LINE_MAX).is_some() {
        return Err(serde::de::Error::custom(format!(
            "a line is at most {} characters",
            Evidence::LINE_MAX
        )));
    }
    Ok(line)
}

/// `line`, cut to [`Evidence::LINE_MAX`] characters.
pub(crate) fn cut(mut line: String) -> String {
    if let Some((cut, _)) = line.char_indices().nth(Evidence::LINE_MAX) {
        line.truncate(cut);
    }
    line
}

impl Evidence {
    /// The longest `line`, in characters.
    pub const LINE_MAX: usize = 600;

    /// Evidence of `line` alone, cut to [`Evidence::LINE_MAX`] characters.
    pub fn new(line: impl Into<String>) -> Self {
        Self {
            line: cut(line.into()),
            ..Self::default()
        }
    }
}

/// The one typed result of a failed act (PROTOCOL.md §8). It says the word, whose matter it is,
/// whether the words went in, and what it rests on. A refusal of protocol 26 is one, and so is
/// the end of a turn that failed. An outcome whose word the reader does not know reads at layer
/// `unknown`, whatever layer it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub word: Word,
    pub layer: Layer,
    pub handed: Handed,
    pub evidence: Evidence,
}

impl<'de> Deserialize<'de> for Outcome {
    fn deserialize<D: serde::Deserializer<'de>>(given: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Given {
            word: Word,
            layer: Layer,
            handed: Handed,
            evidence: Evidence,
        }
        let Given {
            word,
            layer,
            handed,
            evidence,
        } = Given::deserialize(given)?;
        let layer = match word {
            Word::Unknown(_) => Layer::Unknown,
            _ => layer,
        };
        Ok(Self {
            word,
            layer,
            handed,
            evidence,
        })
    }
}

impl Outcome {
    /// `word` with its own layer and handedness, on `line`.
    pub fn new(word: Word, line: impl Into<String>) -> Self {
        Self {
            layer: word.layer(),
            handed: word.handed(),
            evidence: Evidence::new(line),
            word,
        }
    }

    /// The refusal of a program that picked 23, 24 or 25: `{refused, line?}`. An absent word is
    /// `refused`, as 23 reads it.
    pub fn read_23(word: Option<&str>, line: Option<String>) -> Self {
        let word = word.map_or(Word::Refused, |word| Word::read(word, crate::OUTCOMES - 1));
        Self::new(word, line.unwrap_or_default())
    }

    /// The outcome as a program of `kind` may say it: a layer that only the runtime says
    /// (`steery`), or `machine` from a driver, reads as `unknown`, with the word and the line
    /// kept. A program of no known kind (the host channel) may say `machine`.
    pub fn from_program(mut self, kind: Option<Kind>) -> Self {
        let forbidden = match self.layer {
            Layer::Steery => true,
            Layer::Machine => kind == Some(Kind::Harness),
            _ => false,
        };
        if forbidden {
            self.layer = Layer::Unknown;
        }
        self
    }

    /// The `data` of a refusal by a program that picked `protocol`, of a method whose 23 words
    /// are `refuses`: the outcome itself from 26, with a word of 23 alone said as unknown;
    /// `{refused, line?}` before.
    pub(crate) fn data(&self, protocol: u32, refuses: Option<&[&str]>) -> serde_json::Value {
        if protocol >= crate::OUTCOMES {
            let word = self.word.said_in_25();
            let layer = match word {
                Word::Unknown(_) => Layer::Unknown,
                _ => self.layer,
            };
            return serde_json::json!({
                "word": word,
                "layer": layer,
                "handed": self.handed,
                "evidence": self.evidence,
            });
        }
        let mut data = serde_json::json!({ "refused": self.word.said_in_23(refuses) });
        if !self.evidence.line.is_empty() {
            data["line"] = self.evidence.line.as_str().into();
        }
        data
    }
}

/// Reads the `outcome` of a driver's line or turn end: [`Outcome::from_program`] for a driver.
pub(crate) fn driver_outcome<'de, D: serde::Deserializer<'de>>(
    given: D,
) -> Result<Option<Outcome>, D::Error> {
    Ok(Option::<Outcome>::deserialize(given)?
        .map(|outcome| outcome.from_program(Some(Kind::Harness))))
}
