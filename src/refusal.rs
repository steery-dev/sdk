//! The one vocabulary of refusal words, and the [`Outcome`] that carries a word with its layer
//! and evidence (PROTOCOL.md §8). Every method of protocol 24 can refuse with any word of
//! [`ALL`]. The server decides what each `(layer, word)` does; a program only states it.

use serde::{Deserialize, Serialize};

use crate::wire::capacity::Account;

/// Each word: its const, its [`Word`] variant, the [`Layer`] and [`Handed`] that it says when the
/// program gives no other, and whether it is a word of protocol 24 or of 23 alone.
macro_rules! vocabulary {
    (
        24: $( $(#[$doc:meta])* $variant:ident = $name:ident $text:literal, $layer:ident, $handed:ident; )*
        23: $( $(#[$doc23:meta])* $variant23:ident = $name23:ident $text23:literal, $layer23:ident; )*
    ) => {
        $( $(#[$doc])* pub const $name: &str = $text; )*
        $( $(#[$doc23])* pub const $name23: &str = $text23; )*

        /// Every word of protocol 24, valid on every method.
        pub const ALL: &[&str] = &[$($name),*];

        /// The words of protocol 23 that 24 does not have. A program that picked 23 still says
        /// them, and they decode as their own [`Word`]. From 24 on they decode as
        /// [`Word::Unknown`].
        pub const ONLY_23: &[&str] = &[$($name23),*];

        /// A refusal word. An unknown word is [`Word::Unknown`], never an error and never
        /// another word.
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
        }
    };
}

vocabulary! {
    24:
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
    ActUnsupported = ACT_UNSUPPORTED "act-unsupported", Harness, No;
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
    /// A policy of the account refused the request.
    PolicyRefused = POLICY_REFUSED "policy-refused", Account, No;
    /// The store of the harness has no such conversation. Only a lookup in that store says it.
    Gone = GONE "gone", Session, No;
    /// The folder that the conversation ran in does not exist now.
    NoPlace = NO_PLACE "no-place", Session, No;
    /// Someone holds the conversation; `evidence.holder` says who.
    Busy = BUSY "busy", Session, No;
    /// A door did not accept a connection, or the whole line, in time.
    NoDoor = NO_DOOR "no-door", Harness, No;
    /// The door accepted the words and did not send an answer.
    NoAnswer = NO_ANSWER "no-answer", Transport, Maybe;
    /// A stop did not end what ran: something still runs.
    NotStopped = NOT_STOPPED "not-stopped", Harness, No;
    /// A stop named a say, but the turn that runs did not start from that say, or the
    /// program could not tell. The program stopped nothing.
    OtherTurn = OTHER_TURN "other-turn", Harness, No;
    /// The harness refuses a folder that its person did not trust.
    Untrusted = UNTRUSTED "untrusted", Harness, No;
    /// The other side cannot be reached.
    Offline = OFFLINE "offline", Transport, Maybe;
    /// The runtime is older than what the server needs.
    Outdated = OUTDATED "outdated", Steery, No;
    /// Steery's own fault.
    Fault = FAULT "fault", Steery, No;

    23:
    /// A live writer is in the conversation (23; 24 says `busy`).
    HarnessBusy = HARNESS_BUSY "harness-busy", Session;
    /// The store of the harness has no conversation with this id (23; 24 says `gone`).
    NotFound = NOT_FOUND "not-found", Session;
    /// A writer that the runtime did not start is in the conversation, and it has no door
    /// (23; 24 says `busy`).
    Held = HELD "held", Session;
    /// The turn ended, and its harness did not name a conversation (23).
    NoSession = NO_SESSION "no-session", Harness;
    /// Any other reason (23).
    Refused = REFUSED "refused", Unknown;
}

impl Word {
    /// The word as a program that picked `protocol` says it. From 24 on, it is the word itself.
    /// To 23, a word that 23 does not have is said as the 23 word that stood for it.
    pub fn said_in(&self, protocol: u32) -> &str {
        if protocol >= crate::OUTCOMES {
            return self.as_str();
        }
        match self {
            Self::Gone => NOT_FOUND,
            Self::Busy => HARNESS_BUSY,
            Self::Unavailable => LIMITED,
            Self::ActUnsupported => SELECTION_UNSUPPORTED,
            Self::HarnessOutdated | Self::ContextFull => START_FAILED,
            Self::RefusedRequest | Self::PolicyRefused | Self::Outdated | Self::Fault => REFUSED,
            other => other.as_str(),
        }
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

/// A word in an [`Outcome`] reads as protocol 24 reads it: the outcome is a shape of 24 alone.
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
    /// The harness on this machine: its binary, sign-in or model.
    Harness,
    /// The model provider as a whole.
    Provider,
    /// One account at the vendor.
    Account,
    /// The conversation itself.
    Session,
    /// The machine or its host.
    Machine,
    /// What the person asked.
    Person,
    /// Steery's own runtime. Only the runtime says it.
    Steery,
    /// The way between two sides. Only the runtime says it.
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

/// What an outcome rests on: the harness's own line, and the typed facts that it named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// One line for a person, at most [`Evidence::LINE_MAX`] characters: the harness's own
    /// words where it said some.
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
    /// The model vendor (`anthropic`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
}

impl Evidence {
    /// The longest `line`, in characters.
    pub const LINE_MAX: usize = 600;

    /// Evidence of `line` alone, cut to [`Evidence::LINE_MAX`] characters.
    pub fn new(line: impl Into<String>) -> Self {
        let mut line = line.into();
        if let Some((cut, _)) = line.char_indices().nth(Self::LINE_MAX) {
            line.truncate(cut);
        }
        Self {
            line,
            ..Self::default()
        }
    }
}

/// The one typed result of a failed act (PROTOCOL.md §8): the word, whose matter it is, whether
/// the words went in, and what it rests on. A refusal of protocol 24 is one, and so is the end
/// of a turn that failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub word: Word,
    pub layer: Layer,
    pub handed: Handed,
    pub evidence: Evidence,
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

    /// The refusal of a program that picked 23: `{refused, line?}`. An absent word is
    /// `refused`, as 23 reads it.
    pub fn read_23(word: Option<&str>, line: Option<String>) -> Self {
        let word = word.map_or(Word::Refused, |word| Word::read(word, crate::OUTCOMES - 1));
        Self::new(word, line.unwrap_or_default())
    }

    /// The `data` of a refusal by a program that picked `protocol`: the outcome itself from
    /// 24, `{refused, line?}` before.
    pub(crate) fn data(&self, protocol: u32) -> serde_json::Value {
        if protocol >= crate::OUTCOMES {
            return serde_json::to_value(self).unwrap_or_default();
        }
        let mut data = serde_json::json!({ "refused": self.word.said_in(protocol) });
        if !self.evidence.line.is_empty() {
            data["line"] = self.evidence.line.as_str().into();
        }
        data
    }
}
