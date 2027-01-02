//! Every shape the protocol carries (PROTOCOL.md §3–§6). Times are milliseconds since 1970.
//! Every object rejects a field it does not define (§2).

pub mod capacity;
pub mod door;
pub mod harness;
pub mod host;
pub mod hosts;
pub mod process;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The runtime's first request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InitializeParams {
    /// The protocol versions the runtime speaks.
    pub protocol: Vec<u32>,
    /// The runtime that asks.
    pub runtime: Runtime,
    /// The person's home folder.
    pub home: PathBuf,
    /// The runtime's config folder.
    pub config: PathBuf,
    /// The values the person gave for the settings the program declared, and nothing else.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// Each method, and `outcome`, with the newest version of it that the runtime speaks
    /// (version 26, [`crate::method::spoken`]). The runtime sends it only where it offers no
    /// version below 26: a program of 23, 24 or 25 refuses a field that it does not know. Absent:
    /// the runtime speaks version 1 of each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<BTreeMap<String, u32>>,
}

/// The `data` of the one answer to an `initialize` whose `protocol` shares no version with
/// the program: a JSON-RPC error with code `-32602` ([`crate::INVALID_CODE`]), which
/// [`crate::serve`] writes before the program's own `initialize` runs (PROTOCOL.md §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NoCommonProtocol {
    /// Every protocol version that the program speaks, oldest first.
    pub protocols: Vec<u32>,
}

/// The runtime a program runs under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    /// Its release: `6.9.6`.
    pub release: String,
    /// The operating system it runs on, as Rust names it: `linux`, `macos`.
    pub os: String,
    /// The processor architecture, as Rust names it: `x86_64`, `aarch64`.
    pub arch: String,
}

/// What a program is: the answer to `initialize`. A driver answers `harness`. An adapter
/// answers `machine`. A program never answers both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Initialized {
    /// The one protocol version that the program speaks, from the versions that the runtime
    /// offered.
    pub protocol: u32,
    /// Who the program is.
    pub program: ProgramInfo,
    /// A driver's harness: its levels, identity, facts and hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Box<HarnessInfo>>,
    /// An adapter's machine: what it provides, and that kind's facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
    /// The settings the program needs a person to give once.
    #[serde(default)]
    pub settings: Vec<Setting>,
}

impl Initialized {
    /// Checks the rules that the shapes cannot express (PROTOCOL.md §3):
    ///
    /// 1. The program's label, short name, tint and mark stay within their bounds.
    /// 2. A program answers only the object of its kind: `harness` for a driver, `machine`
    ///    for an adapter.
    /// 3. Each level of a driver comes after the level that it needs.
    /// 4. A driver names `live` exactly when it has a door.
    /// 5. A driver names its executables.
    /// 6. The hook events of a driver are unique.
    /// 7. A driver that picked [`crate::METHODS`] or newer declares only methods of a driver
    ///    and `outcome`, each at version 1 or newer, and every one that
    ///    [`HarnessInfo::required`] names.
    ///
    /// The error is the first broken rule, in one line. The id checks itself ([`ProgramId`]).
    pub fn check(&self) -> Result<(), String> {
        self.program.check()?;
        match (self.program.kind, &self.harness, &self.machine) {
            (Kind::Harness, Some(harness), None) => harness.check(self.protocol),
            (Kind::Machine, None, Some(machine)) => machine.check(),
            (Kind::Harness, _, _) => Err("a driver must answer `harness`, not `machine`".into()),
            (Kind::Machine, _, _) => Err("an adapter must answer `machine`, not `harness`".into()),
        }
    }

    /// The answer as the runtime of its `protocol` reads it. Before [`crate::BARE_TOOLS`]
    /// (version 26), a harness says no `bare_tools`. Before [`crate::METHODS`] (version 27),
    /// it says no `methods` and no `preset`.
    pub fn said(&self) -> Result<serde_json::Value, serde_json::Error> {
        let mut said = serde_json::to_value(self)?;
        if let Some(harness) = said
            .get_mut("harness")
            .and_then(serde_json::Value::as_object_mut)
        {
            if self.protocol < crate::BARE_TOOLS {
                harness.remove("bare_tools");
            }
            if self.protocol < crate::METHODS {
                harness.remove("methods");
                harness.remove("preset");
            }
        }
        Ok(said)
    }
}

impl ProgramInfo {
    /// The longest `label`, in characters.
    pub const LABEL_MAX: usize = 40;
    /// The longest `short`, in characters.
    pub const SHORT_MAX: usize = 3;
    /// The longest `mark`, in bytes.
    pub const MARK_MAX: usize = 4096;

    fn check(&self) -> Result<(), String> {
        let line = |text: &str, max: usize| {
            !text.trim().is_empty()
                && text.trim() == text
                && !text.chars().any(char::is_control)
                && text.chars().count() <= max
        };
        if !line(&self.label, Self::LABEL_MAX) {
            return Err(format!(
                "the program's `label` is not one line of 1 to {} characters",
                Self::LABEL_MAX
            ));
        }
        if !line(&self.short, Self::SHORT_MAX) {
            return Err(format!(
                "the program's `short` is not 1 to {} characters",
                Self::SHORT_MAX
            ));
        }
        if let Some(tint) = &self.tint {
            let hex = tint.strip_prefix('#').unwrap_or_default();
            if hex.len() != 6 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(format!(
                    "the program's `tint` {tint:?} is not `#rrggbb` in lowercase"
                ));
            }
        }
        if let Some(mark) = &self.mark {
            let path = mark.trim();
            if path.is_empty()
                || mark.len() > Self::MARK_MAX
                || !path.starts_with(['M', 'm'])
                || !mark.bytes().all(|b| {
                    b.is_ascii_digit()
                        || b" \t\n,.-+eE".contains(&b)
                        || b"MmZzLlHhVvCcSsQqTtAa".contains(&b)
                })
            {
                return Err(format!(
                    "the program's `mark` is not an SVG path's `d` of at most {} bytes",
                    Self::MARK_MAX
                ));
            }
        }
        Ok(())
    }
}

impl Machine {
    fn check(&self) -> Result<(), String> {
        match self {
            Self::Hosts(HostFacts {
                unavailable: Some(why),
                ..
            }) if why.trim().is_empty() || why.contains('\n') => {
                Err("the adapter's `unavailable` is not one line".into())
            }
            _ => Ok(()),
        }
    }
}

impl HarnessInfo {
    /// The longest `taste`, in characters.
    pub const TASTE_MAX: usize = 2000;

    fn check(&self, protocol: u32) -> Result<(), String> {
        let mut named = self.levels.clone();
        named.sort();
        named.dedup();
        if named.is_empty() {
            return Err("the driver names no level".into());
        }
        if named.len() != self.levels.len() {
            return Err("the driver names a level twice".into());
        }
        if named[..] != Level::ALL[..named.len()] {
            return Err("the driver names a level without the level before it".into());
        }
        if named.contains(&Level::Live) != self.facts.door.is_some() {
            return Err("the driver names `live` without a door, or a door without `live`".into());
        }
        if self.identity.executables.iter().all(String::is_empty) {
            return Err("the driver names no executable".into());
        }
        if protocol >= crate::METHODS {
            self.check_methods()?;
        }
        if let Some(taste) = &self.taste
            && (taste.trim().is_empty() || taste.chars().count() > Self::TASTE_MAX)
        {
            return Err(format!(
                "the driver's `taste` is empty or longer than {} characters",
                Self::TASTE_MAX
            ));
        }
        let mut events: Vec<&str> = self.hooks.iter().map(|hook| hook.event.as_str()).collect();
        events.sort_unstable();
        if let Some(twice) = events.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(format!(
                "the driver names the hook event `{}` twice",
                twice[0]
            ));
        }
        Ok(())
    }

    /// Each method that every driver of these levels and door answers at 26, and `outcome`:
    /// `setup/plan`, `sessions/list`, `sessions/locate`; with `drive`, `held`, `idle`,
    /// `capacity`, `start`, `turn/read`, and `stop` unless the door is the plugin's; with a door
    /// of the harness's own, `say` and `pick`.
    pub fn required(&self) -> Vec<&'static str> {
        use crate::method;
        let mut required = vec![
            method::OUTCOME,
            method::SETUP_PLAN,
            method::SESSIONS_LIST,
            method::SESSIONS_LOCATE,
        ];
        let plugin = self.facts.door == Some(harness::LiveDoor::Plugin);
        if self.levels.contains(&Level::Drive) {
            required.extend([
                method::HELD,
                method::IDLE,
                method::CAPACITY,
                method::START,
                method::TURN_READ,
            ]);
            if !plugin {
                required.push(method::STOP);
            }
        }
        if self.facts.door.is_some() && !plugin {
            required.extend([method::SAY, method::PICK]);
        }
        required
    }

    /// The rules of `methods` at 26: each name is a method of a driver ([`crate::method::DRIVER`])
    /// or `outcome`, at version 1 or newer, and every method that [`Self::required`] names is
    /// there.
    fn check_methods(&self) -> Result<(), String> {
        use crate::method;
        for (name, version) in &self.methods {
            if name != method::OUTCOME && !method::DRIVER.contains(&name.as_str()) {
                return Err(format!(
                    "the driver declares `{name}`, which no driver of protocol 27 answers"
                ));
            }
            if *version == 0 {
                return Err(format!("the driver declares `{name}` at version 0"));
            }
        }
        match self
            .required()
            .into_iter()
            .find(|name| !self.methods.contains_key(*name))
        {
            Some(missing) => Err(format!(
                "the driver does not declare `{missing}`, which every driver of its levels answers"
            )),
            None => Ok(()),
        }
    }
}

/// A program's id (PROTOCOL.md §3): lowercase kebab-case, at most 64 characters. For a
/// driver, it is the id of the harness, which `Session.harness` names. Only
/// [`ProgramId::try_from`] and [`str::parse`] make one, so each `ProgramId` is valid. On the
/// wire it is a plain string, and a bad string does not deserialize.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProgramId(String);

impl ProgramId {
    /// The longest id.
    pub const MAX: usize = 64;

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProgramId {
    type Error = String;

    fn try_from(id: String) -> Result<Self, String> {
        let kebab = id.len() <= Self::MAX
            && id.split('-').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            });
        if kebab {
            Ok(Self(id))
        } else {
            Err(format!(
                "`{id}` is not lowercase kebab-case of at most {} characters",
                Self::MAX
            ))
        }
    }
}

impl std::str::FromStr for ProgramId {
    type Err = String;

    fn from_str(id: &str) -> Result<Self, String> {
        Self::try_from(id.to_owned())
    }
}

impl From<ProgramId> for String {
    fn from(id: ProgramId) -> Self {
        id.0
    }
}

impl AsRef<str> for ProgramId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for ProgramId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ProgramId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for ProgramId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ProgramId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for ProgramId {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ProgramId".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^[a-z0-9]+(-[a-z0-9]+)*$",
            "maxLength": Self::MAX,
        })
    }
}

/// Who a program is, and how a person sees it. Each surface where Steery draws a harness or a
/// machine reads these fields and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ProgramInfo {
    /// For a driver, the id that `Session.harness` names. For an adapter, the id that a
    /// machine names as its adapter.
    pub id: ProgramId,
    /// Driver or adapter.
    pub kind: Kind,
    /// The program's own release.
    pub release: String,
    /// Its name as a person reads it, one line of at most [`Self::LABEL_MAX`] characters:
    /// `Claude Code`, `Daytona`.
    pub label: String,
    /// Its name on a tile, one to [`Self::SHORT_MAX`] characters: `CC`.
    pub short: String,
    /// Its colour on a tile, `#rrggbb` in lowercase. Absent: Steery's neutral tint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
    /// Its mark: the `d` of one SVG path in a 24 by 24 box, at most [`Self::MARK_MAX`] bytes.
    /// Surfaces fill the path with the even-odd rule. Absent: the tile shows `short`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
}

/// What a program connects Steery to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One harness: a driver.
    Harness,
    /// One kind of machine: an adapter.
    Machine,
}

/// How much of the work with its harness a driver does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// It reads conversations and answers hooks (§4.1).
    Observe,
    /// It starts, stops and reads turns (§4.2).
    Drive,
    /// It reaches a running conversation through its door (§4.3).
    Live,
}

impl Level {
    /// Every level in order. Each level comes after the level that it needs.
    pub const ALL: [Level; 3] = [Level::Observe, Level::Drive, Level::Live];
}

/// A driver's harness, as `initialize` states it (§3.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HarnessInfo {
    /// Its levels. Each level needs the level before it. The driver names `live` exactly when
    /// it gives `facts.door`.
    pub levels: Vec<Level>,
    /// The oldest release the driver speaks to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<Minimum>,
    /// The action that signs a person in: `run /login`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// How an agent in this harness learns its conversation's id.
    pub knowing: String,
    /// How an agent works best in this harness, in a few short rules. Steery's skill says it
    /// after Steery's own taste, the same words in
    /// every session of the harness. Absent: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taste: Option<String>,
    /// Who writes the lines of its sessions (version 9). Absent: the agent writes them, and
    /// Steery's skill and hooks tell the agent how.
    #[serde(default, skip_serializing_if = "Lines::is_agent")]
    pub lines: Lines,
    /// The operations of Steery's catalog that the harness hosts as its own tools, each with
    /// the name of its tool: `{"cards.put": "card"}` (version 9). Steery's skill and hooks
    /// name each of these operations by its tool name. They name every other operation as
    /// Steery spells it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosted: BTreeMap<String, String>,
    /// One line on how to read its transcript file. Absent: the harness keeps no transcript
    /// file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// How the runtime recognizes the harness's processes.
    pub identity: Identity,
    /// The facts for the setup of the harness and for its MCP calls.
    pub setup: SetupFacts,
    /// Its one-shot reader. Absent: the driver has no reader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<ReaderFacts>,
    /// What the holder rule and offers read.
    pub facts: HarnessFacts,
    /// Every moment of the harness that the runtime reads.
    #[serde(default)]
    pub hooks: Vec<harness::Hook>,
    /// The driver maps `start`'s `bare`. The runtime sends `bare`
    /// only to a driver that says so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bare: bool,
    /// The driver maps `start`'s `bare.tools` (version 26, [`crate::BARE_TOOLS`]), including
    /// `none` for tool-less bare turns. A driver that picked 25 or older says false
    /// ([`Initialized::said`] drops it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bare_tools: bool,
    /// The driver passes `start`'s `session_key` to its harness as the id of a new
    /// conversation, so `named` is that key (version 27, [`crate::METHODS`]). False: the
    /// harness names its own, and the runtime maps the turn to its backing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preset: bool,
    /// Each method that the driver answers, and `outcome` (the shape of an outcome), with the
    /// newest version of each that the driver speaks (version 27, [`crate::METHODS`]):
    /// `{"capacity": 1, "outcome": 1}`. The version that the two sides use is the lower of the
    /// two that they declare ([`crate::method::agreed`]); each side sends only the fields of
    /// that version. The runtime sends only these methods. Every method of protocol 27 is at
    /// version 1. Empty from a driver that picked an older protocol.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub methods: BTreeMap<String, u32>,
}

/// Who writes the lines of a session: the record of what the session does (§3.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Lines {
    /// The agent, through Steery's tools.
    #[default]
    Agent,
    /// The harness itself. Steery tells its agent nothing about the lines.
    Harness,
}

impl Lines {
    /// Whether the agent writes the lines. An absent `lines` means that it does.
    pub fn is_agent(&self) -> bool {
        *self == Lines::Agent
    }
}

/// The oldest release of a harness a driver speaks to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Minimum {
    /// The release.
    pub release: String,
    /// The command that updates the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
}

/// How the runtime recognizes a harness's processes (§3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// The file names that a harness process runs as.
    pub executables: Vec<String>,
    /// A path component that names its package, where an interpreter runs the harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// The variable in which the harness puts the id of its conversation, in its own process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_variable: Option<String>,
    /// The keys in an MCP call's `_meta` where the harness names the conversation of the call
    /// (version 8). They apply where one MCP client serves every conversation that it runs,
    /// and no header can tell whose call it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_meta: Option<CallMeta>,
}

/// Where in an MCP call's `_meta` its harness names whose call it is (§3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CallMeta {
    /// The key whose value is the id of the conversation: the session that Steery files the
    /// call under. For a call of a sub-agent, this is the id of its lead.
    pub session: String,
    /// The key whose value is the id of the sub-agent that makes the call, where that id
    /// differs from the id of the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_agent: Option<String>,
}

/// The facts for the setup of a harness and for its MCP calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetupFacts {
    /// How the agent gets Steery's skill (PROTOCOL.md §3.1).
    pub skill: SkillAt,
    /// The harness cuts the description of an MCP tool before its model reads it. So
    /// `session_start` gives the whole escalation policies.
    pub cuts_tool_text: bool,
    /// The longest time that the harness waits for one MCP call, in seconds, when no entry can
    /// make this time longer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_bound: Option<u32>,
}

/// How an agent gets Steery's skill (§3.1, version 17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkillAt {
    /// The MCP handshake carries the whole skill.
    Handshake,
    /// The harness lists the skill from the entry that `setup/plan` writes. The agent loads
    /// it when told.
    Listed,
    /// The harness's plugin puts the whole skill in the system prompt.
    Prompt,
}

/// A driver's one-shot reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReaderFacts {
    /// What the reader blocks.
    pub sealed: Sealed,
    /// Models that the reader runs, which `models` possibly does not list.
    #[serde(default)]
    pub known: Vec<String>,
    /// The reader runs the harness's own model when it gets no model.
    pub unnamed: bool,
}

/// What a reader blocks (true) or can still reach (false).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Sealed {
    /// Its tools.
    pub tools: bool,
    /// Its MCP servers.
    pub mcp: bool,
    /// Rules and instructions files.
    pub instructions: bool,
    /// Extensions and plugins.
    pub extensions: bool,
    /// Its saved history.
    pub history: bool,
}

/// A driver's facts: what the runtime's holder rule and offers read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HarnessFacts {
    /// A continue names a conversation by its transcript path, not by its id.
    pub by_file: bool,
    /// A continue runs only in the folder the conversation ran in.
    pub resumes_in_place: bool,
    /// A fork can run beside a live writer.
    pub forks_beside: bool,
    /// What a continue keeps without an instruction.
    pub keeps: Keeps,
    /// How the runtime reaches a live conversation. Absent: there is no live door.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<harness::LiveDoor>,
    /// The door itself checks that the conversation is idle when it takes words.
    pub checks_idle: bool,
    /// `start` makes a new worktree for a fork or a new conversation when the call asks for
    /// one.
    pub worktrees: bool,
    /// Every act that the harness can do.
    pub acts: Vec<harness::Act>,
    /// The driver sends `sessions/touched` for every conversation that changes. The runtime
    /// then reads its conversations only when touched, and sweeps none of them (§4.1).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub touches: bool,
}

/// What a continue keeps without an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Keeps {
    /// The model the conversation ran on.
    pub model: bool,
    /// How hard it thought.
    pub thinking: bool,
}

/// An adapter's machine: what it provides, and that kind's facts (§3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "provides", rename_all = "snake_case")]
pub enum Machine {
    /// An operating system: its processes and its service manager (§5.1).
    Processes(ProcessFacts),
    /// Hosts it makes, one for each conversation (§5.2).
    Hosts(HostFacts),
}

/// An operating system's facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ProcessFacts {
    /// The operating system.
    pub os: Os,
    /// The service manager that keeps the runtime in operation.
    pub service: ServiceManager,
}

/// An operating system an adapter provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Macos,
    Linux,
}

/// A service manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServiceManager {
    Launchd,
    Systemd,
}

/// The facts of an adapter that makes hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HostFacts {
    /// What survives `hosts/stop`.
    pub keeps: Survives,
    /// The only folder that survives, where `keeps` is `volume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist: Option<PathBuf>,
    /// The vendor's own idle timer.
    pub idle: Idle,
    /// The optional methods that it has, each by the last word of its name.
    #[serde(default)]
    pub optional: Vec<Optional>,
    /// It accepts `source: {dockerfile}` in `hosts/ensure`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builds: bool,
    /// How `hosts/channel` reaches a host.
    pub channel: Channel,
    /// The operating system inside its hosts.
    pub os: Os,
    /// Why this computer cannot get a host from this adapter, with any settings. It is one
    /// line that names what to install or change. Absent: this computer can get a host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// What survives a host's stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Survives {
    /// The whole filesystem.
    Filesystem,
    /// The filesystem and the memory.
    Memory,
    /// Only the folder in `persist`.
    Volume,
}

/// The idle timer of the vendor behind an adapter that makes hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Idle {
    /// It stops a host after a time without activity.
    Activity,
    /// It stops a host a fixed time after it started.
    Ttl,
    /// It has none.
    None,
}

/// An optional method of an adapter that makes hosts, by the last word of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Optional {
    Archive,
    Pause,
    Fork,
    Keepalive,
    Expose,
}

/// How `hosts/channel` reaches a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// A local command whose standard input and output reach the host (§5.2).
    Argv,
    /// Bytes the adapter carries itself (§5.3).
    Stream,
}

/// A setting a program needs a person to give once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Setting {
    /// Its name, as `initialize` passes it.
    pub name: String,
    /// The runtime keeps it in its private config folder and never shows it again.
    #[serde(default)]
    pub secret: bool,
    /// The program does not run without it.
    #[serde(default)]
    pub required: bool,
    /// One line for a person: what it is and where to find it.
    pub about: String,
}

/// The empty object: the parameters of a method that takes none, and the result of a method
/// that says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// Each field that versions have, as `(method, pointer, since, until)`: the params, result or
/// notification of `method` has the field at `pointer` from version `since` on, and no longer
/// from version `until` on (`u32::MAX`: no version removed it; `0` for `since`: every version
/// before `until` has it). In a pointer, `*` stands for each element of an array. Each shape
/// is one Rust type for every version; this table says which version has which field.
const VERSIONED: &[(&str, &str, u32, u32)] = &[
    (
        crate::method::START,
        "/session_key",
        crate::METHODS,
        u32::MAX,
    ),
    (crate::method::TURN_READ, "/stage", crate::METHODS, u32::MAX),
    (crate::method::TURN_READ, "/retry", crate::METHODS, u32::MAX),
    (
        crate::method::TURN_READ,
        "/outcome",
        crate::OUTCOMES,
        u32::MAX,
    ),
    (
        crate::method::TURN_READ,
        "/ended/outcome",
        crate::OUTCOMES,
        u32::MAX,
    ),
    (
        crate::method::TURN_READ,
        "/ended/account",
        crate::CAPACITY,
        u32::MAX,
    ),
    (
        crate::method::TURN_READ,
        "/ended/vendor_model",
        crate::CAPACITY,
        u32::MAX,
    ),
    (crate::method::TURN_READ, "/refused", 0, crate::OUTCOMES),
    (crate::method::TURN_READ, "/ended/error", 0, crate::OUTCOMES),
    (
        crate::method::IDLE,
        "/sample/account",
        crate::CAPACITY,
        u32::MAX,
    ),
    (
        crate::method::IDLE,
        "/sample/vendor_model",
        crate::CAPACITY,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/account",
        crate::CAPACITY,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/vendor_model",
        crate::CAPACITY,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/statuses",
        crate::PROGRAM_STATUS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/group",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/server",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/detail",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/about",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/output",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/output_at",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/children/*/detail",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::SESSION_CHANGED,
        "/state/calls/*/children/*/about",
        crate::LIVE_CALL_DETAILS,
        u32::MAX,
    ),
    (
        crate::method::START,
        "/bare/tools",
        crate::BARE_TOOLS,
        u32::MAX,
    ),
    (
        crate::method::SESSIONS_READ,
        "/events/*/call/edited_paths",
        crate::CALL_EDITED_PATHS,
        u32::MAX,
    ),
    (
        crate::method::SESSIONS_FOLD,
        "/events/*/call/edited_paths",
        crate::CALL_EDITED_PATHS,
        u32::MAX,
    ),
    (
        crate::method::TURN_READ,
        "/events/*/call/edited_paths",
        crate::CALL_EDITED_PATHS,
        u32::MAX,
    ),
    (
        crate::method::HOOK_READ,
        "/moment/call/edited_paths",
        crate::CALL_EDITED_PATHS,
        u32::MAX,
    ),
];

/// The fields of `method`'s shape that `protocol` does not have.
fn not_in(protocol: u32, method: &str) -> impl Iterator<Item = &'static str> {
    VERSIONED
        .iter()
        .filter(move |(name, _, since, until)| {
            *name == method && (protocol < *since || protocol >= *until)
        })
        .map(|(_, pointer, ..)| *pointer)
}

/// Writes `value`, the params, result or notification of `method`, as a side that `protocol`
/// was picked with says it: without the fields that the version has not (26's for 23, 24 and 25,
/// a model's `access` for 23, `turn/read`'s `refused` for 26). [`crate::serve`] and
/// [`crate::client::Client`] call it on what they send, so a program builds one shape for
/// every version.
pub fn said_in(protocol: u32, method: &str, value: &mut serde_json::Value) {
    for pointer in not_in(protocol, method) {
        remove(value, &pointer[1..]);
    }
}

/// Like [`said_in`], also applying per-method version downgrades for `method_version`
/// ([`crate::method::agreed`]). For `mcp/list` version 1, folds `ambient` servers back into
/// `servers` (deduplicated by `server` name) and removes `ambient`.
pub fn said_in_method(
    protocol: u32,
    method_version: u32,
    method: &str,
    value: &mut serde_json::Value,
) {
    said_in(protocol, method, value);
    if method == crate::method::MCP_LIST
        && method_version < crate::method::MCP_LIST_AMBIENT
        && let Some(fields) = value.as_object_mut()
        && let Some(ambient) = fields.remove("ambient")
        && let serde_json::Value::Array(ambient_items) = ambient
        && !ambient_items.is_empty()
    {
        let servers = fields
            .entry("servers")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        if let serde_json::Value::Array(items) = servers {
            for entry in ambient_items {
                let name = entry.get("server").and_then(serde_json::Value::as_str);
                let duplicate = name.is_some_and(|want| {
                    items.iter().any(|existing| {
                        existing.get("server").and_then(serde_json::Value::as_str) == Some(want)
                    })
                });
                if !duplicate {
                    items.push(entry);
                }
            }
        }
    }
}

/// Checks `value`, the params, result or notification of `method` that a side picked with
/// `protocol` sent: the error names a field that `protocol` does not have (`turn/read`'s
/// `refused` at 26, `start`'s `session_key` at 23, 24 and 25, `models`' `/models/*/access` at 23).
pub fn check_said(protocol: u32, method: &str, value: &serde_json::Value) -> Result<(), String> {
    match not_in(protocol, method).find(|pointer| has(value, &pointer[1..])) {
        Some(pointer) => Err(format!(
            "`{method}` at protocol {protocol} has no field `{pointer}`"
        )),
        None => Ok(()),
    }
}

/// Like [`check_said`], also enforcing per-method version bounds for `method_version`
/// ([`crate::method::agreed`]).
pub fn check_said_method(
    protocol: u32,
    method_version: u32,
    method: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    check_said(protocol, method, value)?;
    if method == crate::method::MCP_LIST
        && method_version < crate::method::MCP_LIST_AMBIENT
        && has(value, "ambient")
    {
        return Err(format!(
            "`{method}` at version {method_version} has no field `/ambient`"
        ));
    }
    Ok(())
}

/// The first step of `path`, a pointer without its leading `/`, and the steps after it.
fn split(path: &str) -> (&str, Option<&str>) {
    match path.split_once('/') {
        Some((step, rest)) => (step, Some(rest)),
        None => (path, None),
    }
}

/// Whether `value` has a field at `path` ([`VERSIONED`]'s pointers, without the leading `/`).
fn has(value: &serde_json::Value, path: &str) -> bool {
    let (step, rest) = split(path);
    match (value, rest) {
        (serde_json::Value::Array(items), Some(rest)) if step == "*" => {
            items.iter().any(|item| has(item, rest))
        }
        (serde_json::Value::Object(fields), None) => fields.contains_key(step),
        (serde_json::Value::Object(fields), Some(rest)) => {
            fields.get(step).is_some_and(|field| has(field, rest))
        }
        _ => false,
    }
}

/// Removes the field at `path` from `value`, at each element where `path` says `*`.
fn remove(value: &mut serde_json::Value, path: &str) {
    let (step, rest) = split(path);
    match (value, rest) {
        (serde_json::Value::Array(items), Some(rest)) if step == "*" => {
            for item in items {
                remove(item, rest);
            }
        }
        (serde_json::Value::Object(fields), None) => {
            fields.remove(step);
        }
        (serde_json::Value::Object(fields), Some(rest)) => {
            if let Some(field) = fields.get_mut(step) {
                remove(field, rest);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(unavailable: Option<&str>) -> Initialized {
        let mut machine = serde_json::json!({"provides": "hosts", "keeps": "filesystem",
            "idle": "activity", "optional": [], "channel": "argv", "os": "linux"});
        if let Some(why) = unavailable {
            machine["unavailable"] = why.into();
        }
        serde_json::from_value(serde_json::json!({"protocol": 3,
            "program": {"id": "daytona", "kind": "machine", "release": "0.1.0", "label": "Daytona", "short": "Dt"},
            "machine": machine}))
        .unwrap()
    }

    /// An adapter that cannot work from this computer says why in one line (§3.2); absent,
    /// it can, and a line that is empty or more than one is not an answer.
    #[test]
    fn an_adapter_that_makes_hosts_says_in_one_line_why_it_is_unavailable() {
        assert_eq!(adapter(None).check(), Ok(()));
        let unavailable = adapter(Some("install an OpenSSH client"));
        assert_eq!(unavailable.check(), Ok(()));
        let Some(Machine::Hosts(facts)) = &unavailable.machine else {
            panic!("no host facts");
        };
        assert_eq!(
            facts.unavailable.as_deref(),
            Some("install an OpenSSH client")
        );
        for bad in ["", " ", "one\ntwo"] {
            assert!(adapter(Some(bad)).check().is_err(), "{bad:?}");
        }
    }

    /// Every surface draws a program from its label, short name, tint and mark alone, so a
    /// program says them within their bounds or is not read: a label of more than one line,
    /// an empty or long short name, a tint that is not `#rrggbb`, a mark that is not an SVG
    /// path or is longer than 4096 bytes.
    #[test]
    fn a_program_says_its_look_within_bounds() {
        let with = |edit: &dyn Fn(&mut ProgramInfo)| {
            let mut initialized = adapter(None);
            edit(&mut initialized.program);
            initialized.check()
        };
        assert_eq!(
            with(&|p| {
                p.tint = Some("#1f2937".into());
                p.mark = Some("M4 4h16v16H4z M10 10h4v4h-4z".into());
            }),
            Ok(())
        );
        for (bad, why) in [
            (
                &(|p: &mut ProgramInfo| p.label = "Two\nlines".into()) as &dyn Fn(&mut ProgramInfo),
                "a label of two lines",
            ),
            (
                &|p| p.label = " Daytona".into(),
                "a label with a leading space",
            ),
            (&|p| p.short = String::new(), "no short name"),
            (&|p| p.short = "Dayt".into(), "a short name of four"),
            (&|p| p.tint = Some("#1F2937".into()), "an uppercase tint"),
            (&|p| p.tint = Some("navy".into()), "a named colour"),
            (&|p| p.mark = Some("<svg/>".into()), "markup as a mark"),
            (
                &|p| p.mark = Some("4 4h16".into()),
                "a path without a move first",
            ),
            (
                &|p| p.mark = Some(format!("M0 0{}", " h1".repeat(2000))),
                "a mark over 4096 bytes",
            ),
        ] {
            assert!(with(bad).is_err(), "{why} is refused");
        }
    }

    /// `session/changed` carries `state.statuses` only from protocol 25 (`PROGRAM_STATUS`).
    #[test]
    fn session_changed_statuses_is_gated_to_protocol_25() {
        let with_statuses = serde_json::json!({
            "session": "s1",
            "state": {
                "turn": "idle",
                "calls": [],
                "statuses": [
                    {"id": "worker/1", "state": "working", "app": "pi-subagents", "since": 1, "updated_at": 2}
                ]
            }
        });
        assert_eq!(
            check_said(25, crate::method::SESSION_CHANGED, &with_statuses),
            Ok(())
        );
        assert_eq!(
            check_said(24, crate::method::SESSION_CHANGED, &with_statuses),
            Err("`session/changed` at protocol 24 has no field `/state/statuses`".into())
        );
        let mut stripped = with_statuses.clone();
        said_in(24, crate::method::SESSION_CHANGED, &mut stripped);
        assert_eq!(
            check_said(24, crate::method::SESSION_CHANGED, &stripped),
            Ok(())
        );
        assert!(stripped.pointer("/state/statuses").is_none());
        let mut kept = with_statuses;
        said_in(25, crate::method::SESSION_CHANGED, &mut kept);
        assert!(kept.pointer("/state/statuses").is_some());
    }

    /// `session/changed` carries rich `LiveCall` detail fields only from protocol 28
    /// (`LIVE_CALL_DETAILS`).
    #[test]
    fn session_changed_live_call_details_is_gated_to_protocol_28() {
        let with_details = serde_json::json!({
            "session": "s1",
            "state": {
                "calls": [{
                    "id": "c1",
                    "tool": "run_command",
                    "since": 100,
                    "group": "shell",
                    "detail": "cargo test -p acp-family",
                    "about": "Run ACP unit tests",
                    "output": "test door::wake ... ok",
                    "output_at": 200,
                    "children": [{"id": "ch1", "tool": "read_file", "detail": "door.rs"}]
                }]
            }
        });
        assert_eq!(
            check_said(28, crate::method::SESSION_CHANGED, &with_details),
            Ok(())
        );
        assert!(check_said(27, crate::method::SESSION_CHANGED, &with_details).is_err());
        let mut stripped = with_details.clone();
        said_in(27, crate::method::SESSION_CHANGED, &mut stripped);
        assert_eq!(
            check_said(27, crate::method::SESSION_CHANGED, &stripped),
            Ok(())
        );
        assert!(stripped.pointer("/state/calls/0/detail").is_none());
        assert!(stripped.pointer("/state/calls/0/group").is_none());
        assert!(stripped.pointer("/state/calls/0/output").is_none());
        assert!(
            stripped
                .pointer("/state/calls/0/children/0/detail")
                .is_none()
        );
        assert_eq!(
            stripped
                .pointer("/state/calls/0/tool")
                .and_then(|v| v.as_str()),
            Some("run_command")
        );
    }

    /// `Call.edited_paths` is carried on `sessions/read`, `sessions/fold`, `turn/read`, and
    /// `hook/read` only from protocol 29 (`CALL_EDITED_PATHS`).
    #[test]
    fn call_edited_paths_is_gated_to_protocol_29() {
        let events_payload = serde_json::json!({
            "events": [{
                "type": "call_began",
                "at": 100,
                "call": {
                    "id": "c1",
                    "tool": "apply_patch",
                    "input": "*** Begin Patch\n*** Update File: src/lib.rs\n*** End Patch",
                    "group": "files-edit",
                    "edited_paths": ["src/lib.rs"]
                }
            }]
        });
        for method in [
            crate::method::SESSIONS_READ,
            crate::method::SESSIONS_FOLD,
            crate::method::TURN_READ,
        ] {
            assert_eq!(check_said(29, method, &events_payload), Ok(()), "{method}");
            assert!(
                check_said(28, method, &events_payload).is_err(),
                "{method} must reject edited_paths on protocol 28"
            );
            let mut stripped = events_payload.clone();
            said_in(28, method, &mut stripped);
            assert_eq!(check_said(28, method, &stripped), Ok(()), "{method}");
            assert!(
                stripped.pointer("/events/0/call/edited_paths").is_none(),
                "{method}"
            );
            assert_eq!(
                stripped
                    .pointer("/events/0/call/tool")
                    .and_then(|v| v.as_str()),
                Some("apply_patch")
            );
        }
        let hook_payload = serde_json::json!({
            "moment": {
                "event": "before_call",
                "external_id": "s1",
                "call": {
                    "id": "c2",
                    "tool": "write_to_file",
                    "input": {"TargetFile": "/tmp/a.rs"},
                    "group": "files-edit",
                    "edited_paths": ["/tmp/a.rs"]
                }
            }
        });
        assert_eq!(
            check_said(29, crate::method::HOOK_READ, &hook_payload),
            Ok(())
        );
        assert!(check_said(28, crate::method::HOOK_READ, &hook_payload).is_err());
        let mut stripped = hook_payload.clone();
        said_in(28, crate::method::HOOK_READ, &mut stripped);
        assert_eq!(check_said(28, crate::method::HOOK_READ, &stripped), Ok(()));
        assert!(stripped.pointer("/moment/call/edited_paths").is_none());
    }

    /// `start` carries `bare.tools` and `initialize` carries `harness.bare_tools` only from
    /// protocol 26 (`BARE_TOOLS`).
    #[test]
    fn bare_tools_is_gated_to_protocol_26() {
        let with_tools = serde_json::json!({
            "act": "new",
            "cwd": "/tmp",
            "folder": "/tmp/turn",
            "worktree": false,
            "reads": [],
            "bare": {
                "system": "Draw strokes only.",
                "tools": "none"
            }
        });
        assert_eq!(check_said(26, crate::method::START, &with_tools), Ok(()));
        assert_eq!(
            check_said(25, crate::method::START, &with_tools),
            Err("`start` at protocol 25 has no field `/bare/tools`".into())
        );
        let mut stripped = with_tools.clone();
        said_in(25, crate::method::START, &mut stripped);
        assert_eq!(check_said(25, crate::method::START, &stripped), Ok(()));
        assert!(stripped.pointer("/bare/tools").is_none());
        let mut kept = with_tools;
        said_in(26, crate::method::START, &mut kept);
        assert_eq!(
            kept.pointer("/bare/tools"),
            Some(&serde_json::json!("none"))
        );

        let default_bare = harness::Bare {
            system: "Chat prompt".into(),
            tools: harness::BareTools::Shell,
        };
        let encoded = serde_json::to_value(&default_bare).unwrap();
        assert!(encoded.get("tools").is_none());

        let mut init_25 = Initialized {
            protocol: 25,
            program: ProgramInfo {
                id: "demo".parse().unwrap(),
                kind: Kind::Harness,
                label: "Demo".into(),
                short: "Dm".into(),
                release: "0.1.0".into(),
                tint: None,
                mark: None,
            },
            harness: Some(Box::new(HarnessInfo {
                levels: vec![Level::Observe],
                minimum: None,
                sign_in: None,
                knowing: "Demo".into(),
                taste: None,
                lines: Lines::Agent,
                hosted: Default::default(),
                transcript: None,
                identity: Identity {
                    executables: vec!["demo".into()],
                    package: None,
                    session_variable: None,
                    call_meta: None,
                },
                setup: SetupFacts {
                    skill: SkillAt::Listed,
                    cuts_tool_text: false,
                    call_bound: None,
                },
                reader: None,
                facts: HarnessFacts {
                    by_file: false,
                    resumes_in_place: false,
                    forks_beside: false,
                    keeps: Keeps {
                        model: false,
                        thinking: false,
                    },
                    door: None,
                    checks_idle: false,
                    worktrees: false,
                    acts: Vec::new(),
                    touches: false,
                },
                hooks: Vec::new(),
                bare: true,
                bare_tools: true,
                preset: false,
                methods: BTreeMap::new(),
            })),
            machine: None,
            settings: Vec::new(),
        };
        assert!(
            init_25
                .said()
                .unwrap()
                .pointer("/harness/bare_tools")
                .is_none()
        );
        init_25.protocol = 26;
        assert_eq!(
            init_25.said().unwrap().pointer("/harness/bare_tools"),
            Some(&serde_json::json!(true))
        );
    }

    #[test]
    fn mcp_list_version_splits_or_folds_ambient() {
        let listed = serde_json::json!({
            "servers": [{"server": "steery", "url": "https://steery.dev/mcp"}],
            "ambient": [
                {"server": "github", "url": "https://api.githubcopilot.com/mcp"},
                {"server": "steery", "url": "https://steery.dev/mcp"}
            ],
            "complete": false,
            "watch": ["/tmp/mcp.json"]
        });
        assert_eq!(
            check_said_method(27, 2, crate::method::MCP_LIST, &listed),
            Ok(())
        );
        assert_eq!(
            check_said_method(27, 1, crate::method::MCP_LIST, &listed),
            Err("`mcp/list` at version 1 has no field `/ambient`".into())
        );

        let mut v1 = listed.clone();
        said_in_method(27, 1, crate::method::MCP_LIST, &mut v1);
        assert_eq!(
            check_said_method(27, 1, crate::method::MCP_LIST, &v1),
            Ok(())
        );
        assert!(v1.get("ambient").is_none());
        assert_eq!(
            v1["servers"],
            serde_json::json!([
                {"server": "steery", "url": "https://steery.dev/mcp"},
                {"server": "github", "url": "https://api.githubcopilot.com/mcp"}
            ])
        );

        let mut v2 = listed;
        said_in_method(27, 2, crate::method::MCP_LIST, &mut v2);
        assert_eq!(v2["servers"].as_array().unwrap().len(), 1);
        assert_eq!(v2["ambient"].as_array().unwrap().len(), 2);
    }
}
