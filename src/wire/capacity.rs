//! `capacity` (PROTOCOL.md §4.2, version [`crate::CAPACITY`]): the models that a harness runs
//! here, and what each of its accounts has left. It replaces `models` and `quota`. Its
//! parameters are [`super::Empty`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What `capacity` answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Capacity {
    /// Each model that the harness runs here, with its default first.
    pub models: Vec<Model>,
    /// Each account that the harness can run on here.
    pub identities: Vec<Identity>,
    /// The files whose change changes the answer.
    pub watch: Vec<PathBuf>,
}

/// One model that a harness runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "CapacityModel"))]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// Its id, as the harness spells it: what `start` and `pick` take.
    pub model: String,
    /// Its name as a person reads it (`Opus to plan, Sonnet to work`). Absent: `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The vendor that serves it, a lowercase token (`anthropic`, `google`). Absent: the
    /// driver cannot name it (an alias, a model of a provider that the harness hides). A model
    /// with no vendor maps to no bucket, so its allowance reads `unknown`.
    #[serde(
        default,
        deserialize_with = "vendor_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[a-z0-9-]+$")))]
    pub vendor: Option<String>,
    /// The vendor's own id of the model (`claude-opus-4-5`). Absent: the driver cannot name
    /// it; a run's `ended.vendor_model` names it later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_model: Option<String>,
    /// The thinking levels that it takes, in the harness's own words.
    pub levels: Vec<String>,
    /// Where the model is an alias, the `vendor_model`s that it runs. Empty: it runs itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<String>,
    /// US dollars per million input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Whose road the harness reaches the model by, as `models` says it at 24
    /// ([`crate::MODEL_ACCESS`]). Absent: the driver cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<super::harness::Access>,
    /// Whether the harness reaches the endpoint that its own configuration names for this
    /// model, as the driver found it for this answer. Absent: the driver cannot tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<Reach>,
}

/// Whether a harness reaches the endpoint of a model's road (version 25, [`crate::CAPACITY`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "CapacityReach"))]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Reach {
    /// The endpoint gave an HTTP answer within the bound. Its status is not read.
    Reached,
    /// The endpoint gave no HTTP answer. `why` says which failure, in one line that names only
    /// the scheme, host and port of the endpoint: `connection refused at http://127.0.0.1:8317`.
    Unreached {
        /// At most [`crate::refusal::Evidence::LINE_MAX`] characters. A longer line does not
        /// decode.
        #[serde(deserialize_with = "crate::refusal::line")]
        #[cfg_attr(feature = "schema", schemars(length(max = 600)))]
        why: String,
    },
}

impl Reach {
    /// `unreached`, with `why` cut to [`crate::refusal::Evidence::LINE_MAX`] characters.
    pub fn unreached(why: impl Into<String>) -> Self {
        Self::Unreached {
            why: crate::refusal::cut(why.into()),
        }
    }
}

/// One account of a harness at one vendor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "CapacityIdentity"))]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// The vendor, a lowercase token.
    #[serde(deserialize_with = "vendor")]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[a-z0-9-]+$")))]
    pub vendor: String,
    /// The account. `null`: the harness names none, so it is explicitly unknown.
    pub account: Option<Account>,
    /// Whether the harness is signed in to it here, as the harness says.
    pub signed_in: SignedIn,
    /// When it last signed in here, as the harness keeps it. Milliseconds since 1970. Only with
    /// `signed_in: yes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_at: Option<u64>,
    /// Each allowance of the account that the vendor counts.
    pub buckets: Vec<Bucket>,
}

/// An account, never its secret: the hash of the vendor's most specific non-secret id, and what
/// that id names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The lowercase hex SHA-256 of `steery-account:<vendor>:<id>` ([`Account::of`]).
    #[serde(deserialize_with = "hex64")]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[0-9a-f]{64}$")))]
    pub hash: String,
    /// What the id names.
    pub kind: AccountKind,
}

impl Account {
    /// The account whose most specific non-secret id at `vendor` is `id`, which names `kind`.
    /// Never pass a token, a key or an email. The error says why `vendor` is no lowercase
    /// token (`[a-z0-9-]+`).
    pub fn of(vendor: &str, id: &str, kind: AccountKind) -> Result<Self, String> {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        token(vendor)?;
        let digest = Sha256::new()
            .chain_update("steery-account:")
            .chain_update(vendor)
            .chain_update(":")
            .chain_update(id)
            .finalize();
        let mut hash = String::with_capacity(64);
        for byte in digest {
            let _ = write!(hash, "{byte:02x}");
        }
        Ok(Self { hash, kind })
    }
}

/// Whether `vendor` is a lowercase token: `[a-z0-9-]+`.
fn token(vendor: &str) -> Result<(), String> {
    let token = !vendor.is_empty()
        && vendor
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if token {
        Ok(())
    } else {
        Err(format!("the vendor {vendor:?} is not a lowercase token"))
    }
}

/// Reads a vendor: a lowercase token.
fn vendor<'de, D: serde::Deserializer<'de>>(given: D) -> Result<String, D::Error> {
    let vendor = String::deserialize(given)?;
    token(&vendor).map_err(serde::de::Error::custom)?;
    Ok(vendor)
}

/// Reads an optional vendor: a lowercase token where present.
pub(crate) fn vendor_opt<'de, D: serde::Deserializer<'de>>(
    given: D,
) -> Result<Option<String>, D::Error> {
    let vendor = Option::<String>::deserialize(given)?;
    if let Some(vendor) = &vendor {
        token(vendor).map_err(serde::de::Error::custom)?;
    }
    Ok(vendor)
}

/// Reads 64 lowercase hex digits.
fn hex64<'de, D: serde::Deserializer<'de>>(given: D) -> Result<String, D::Error> {
    let hash = String::deserialize(given)?;
    if hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(hash)
    } else {
        Err(serde::de::Error::custom(
            "an account hash is 64 lowercase hex digits",
        ))
    }
}

/// What an account's id names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    /// An organization, which several people can share.
    Org,
    /// One person's seat.
    Seat,
    /// One API key.
    Key,
}

/// Whether a harness is signed in to an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SignedIn {
    Yes,
    No,
    /// The driver cannot tell.
    Unknown,
}

/// One allowance of an account, as the vendor counts it. A bucket that says `ok`, `low` or
/// `exhausted` rests on a counted window or on the vendor's own word (`vendor_said`). A bucket
/// that rests on neither does not decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    /// The vendor's id of the allowance, with the vendor first: `anthropic:weekly-opus`.
    pub bucket: String,
    /// The models that spend it.
    pub models: BucketModels,
    /// What it can do now.
    pub state: BucketState,
    /// Each window that the vendor counts, with what is left. Empty where it counts none.
    pub windows: Vec<Window>,
    /// The vendor itself said `state` (its own state word), where no window counts it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vendor_said: bool,
    /// When it takes work again, where the vendor refused for it. Milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<u64>,
}

impl<'de> Deserialize<'de> for Bucket {
    fn deserialize<D: serde::Deserializer<'de>>(given: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Given {
            bucket: String,
            models: BucketModels,
            state: BucketState,
            windows: Vec<Window>,
            #[serde(default)]
            vendor_said: bool,
            #[serde(default)]
            retry_at: Option<u64>,
        }
        let given = Given::deserialize(given)?;
        if given.state != BucketState::Unknown && given.windows.is_empty() && !given.vendor_said {
            return Err(serde::de::Error::custom(
                "a bucket that is not `unknown` needs a counted window or `vendor_said`",
            ));
        }
        Ok(Self {
            bucket: given.bucket,
            models: given.models,
            state: given.state,
            windows: given.windows,
            vendor_said: given.vendor_said,
            retry_at: given.retry_at,
        })
    }
}

/// The models that spend a bucket: at least one `vendor_model`, or every model of the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BucketModels {
    /// `"all"`.
    All,
    /// Their `vendor_model`s, at least one.
    Models(Vec<String>),
}

impl Serialize for BucketModels {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => serializer.serialize_str("all"),
            Self::Models(models) => models.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for BucketModels {
    fn deserialize<D: serde::Deserializer<'de>>(given: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Given {
            Word(String),
            Models(Vec<String>),
        }
        match Given::deserialize(given)? {
            Given::Word(word) if word == "all" => Ok(Self::All),
            Given::Models(models) if !models.is_empty() => Ok(Self::Models(models)),
            _ => Err(serde::de::Error::custom(
                "a bucket's `models` is \"all\" or at least one model",
            )),
        }
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for BucketModels {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "BucketModels".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "anyOf": [
                {"const": "all"},
                {"type": "array", "items": {"type": "string"}, "minItems": 1},
            ],
        })
    }
}

/// What a bucket can do now. `ok`, `low` and `exhausted` rest on counted windows or the vendor's
/// own word; with neither, it is `unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BucketState {
    /// It takes work.
    Ok,
    /// It takes work, and a window is nearly used up.
    Low,
    /// The vendor refused for it.
    Exhausted,
    /// Nothing counts it.
    Unknown,
}

/// One window of a bucket, counted over a span of time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// The span, as the vendor counts it: `5h`, `weekly`.
    pub id: String,
    /// What is left, from 0 to 100. More does not decode.
    #[serde(deserialize_with = "percent")]
    #[cfg_attr(feature = "schema", schemars(range(max = 100)))]
    pub left_pct: u8,
    /// When it is full again. Milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
}

/// Reads a share from 0 to 100.
fn percent<'de, D: serde::Deserializer<'de>>(given: D) -> Result<u8, D::Error> {
    let percent = u8::deserialize(given)?;
    if percent > 100 {
        return Err(serde::de::Error::custom("a share is at most 100"));
    }
    Ok(percent)
}
