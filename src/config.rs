//! Configuration: defaults, KDL file, environment variables, then CLI flags.
//! The KDL schema is unchanged from the previous C++ implementation (minus the removed `ipc`
//! node); the file is parsed with the Rust `kdl` crate.

use std::env;
use std::fs;

use anyhow::{Result, anyhow, bail};
use clap::{ArgAction, Parser};
use kdl::{KdlDocument, KdlNode, KdlValue};

const MIN_DIMENSION: i32 = 64;
const MAX_DIMENSION: i32 = 4096;
const MAX_FPS: i32 = 1000;
const MAX_MERGE_MS: i64 = 3_600_000;

#[derive(Parser, Debug, Clone, Default)]
#[command(
    name = "pw-live-danmaku",
    version,
    about = "Bilibili live chat TUI with an optional PipeWire overlay"
)]
pub struct Cli {
    #[arg(long)] pub config: Option<String>,
    #[arg(long)] pub room: Option<String>,
    #[arg(long)] pub source: Option<String>,
    #[arg(long)] pub cookie: Option<String>,
    #[arg(long)] pub cookie_file: Option<String>,
    #[arg(long)] pub access_key_id: Option<String>,
    #[arg(long)] pub access_key_secret: Option<String>,
    #[arg(long)] pub project_id: Option<String>,
    #[arg(long)] pub identity_code: Option<String>,
    #[arg(long)] pub font: Option<String>,
    #[arg(long)] pub font_size: Option<f64>,
    #[arg(long)] pub card_font_size: Option<f64>,
    #[arg(long, action = ArgAction::Append)] pub font_file: Vec<String>,
    #[arg(long)] pub entry_merge: Option<i64>,
    #[arg(long)] pub gift_merge: Option<i64>,
    #[arg(long)] pub node: Option<String>,
    #[arg(long)] pub desc: Option<String>,
    #[arg(long)] pub size: Option<String>,
    #[arg(long)] pub fps: Option<i32>,
    #[arg(long)] pub dump: Option<String>,
    #[arg(long)] pub count: Option<i32>,
    #[arg(long)] pub history: Option<i32>,
    #[arg(long)] pub history_file: Option<String>,
    #[arg(long)] pub history_label: Option<String>,
    /// Serve the same rows on a local loopback WebSocket (like the old --ws feed)
    #[arg(long, num_args = 0..=1, default_missing_value = "8765", value_name = "PORT")]
    pub ws: Option<u16>,
    #[arg(long)] pub ws_rtf: bool,
    #[arg(long)] pub seconds: Option<i32>,
    #[arg(long)] pub demo: bool,
    #[arg(long, short = 'v')] pub verbose: bool,
    /// Run the terminal UI (default when neither --tui nor --overlay is given)
    #[arg(long)] pub tui: bool,
    /// Run the PipeWire video overlay (can be combined with --tui or used alone)
    #[arg(long)] pub overlay: bool,
    #[arg(long)] pub no_images: bool,
    #[arg(long)] pub max_messages: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub config_path: String,
    pub source: String,
    pub room: String,
    pub cookie: String,
    pub cookie_file: String,
    pub access_key_id: String,
    pub access_key_secret: String,
    pub project_id: i64,
    pub identity_code: String,
    pub node: String,
    pub desc: String,
    pub dump: String,
    pub font_files: Vec<String>,
    pub font: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub count: i32,
    pub seconds: i32,
    pub history_rows: i32,
    pub history_file: String,
    pub history_label: Option<String>,
    pub entry_merge_ms: i64,
    pub gift_merge_ms: i64,
    pub font_size: f64,
    pub card_font_size: f64,
    pub verbose: bool,
    pub demo: bool,
    pub ws_port: u16,
    pub ws_rtf: bool,
    pub tui: bool,
    pub overlay: bool,
    pub tui_images: bool,
    pub max_messages: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            config_path: String::new(),
            source: "web".into(),
            room: String::new(),
            cookie: String::new(),
            cookie_file: String::new(),
            access_key_id: String::new(),
            access_key_secret: String::new(),
            project_id: 0,
            identity_code: String::new(),
            node: "pw-live-danmaku".into(),
            desc: "Live Chat".into(),
            dump: String::new(),
            font_files: Vec::new(),
            font: String::new(),
            width: 480,
            height: 1080,
            fps: 30,
            count: 0,
            seconds: 0,
            history_rows: 0,
            history_file: String::new(),
            history_label: None,
            entry_merge_ms: crate::model::EntryMerger::DEFAULT_WINDOW_MS,
            gift_merge_ms: crate::model::GiftMerger::DEFAULT_WINDOW_MS,
            font_size: 0.0,
            card_font_size: 0.0,
            verbose: false,
            demo: false,
            ws_port: 0,
            ws_rtf: false,
            tui: false,
            overlay: false,
            tui_images: true,
            max_messages: 300,
        }
    }
}

pub fn expand_tilde(path: &str) -> String {
    if path == "~" || path.starts_with("~/") {
        if let Ok(home) = env::var("HOME") {
            if !home.is_empty() {
                return format!("{home}{}", &path[1..]);
            }
        }
    }
    path.to_owned()
}

pub fn default_config_path() -> String {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if xdg.starts_with('/') {
            return format!("{xdg}/pw-live-danmaku/config.kdl");
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            return format!("{home}/.config/pw-live-danmaku/config.kdl");
        }
    }
    String::new()
}

pub fn parse_bool_value(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn node_args<'a>(node: &'a KdlNode, source: &str) -> Result<Vec<&'a KdlValue>> {
    let mut args = Vec::new();
    for entry in node.entries() {
        if entry.name().is_some() {
            bail!("{source}: node '{}': properties are not supported", node.name().value());
        }
        args.push(entry.value());
    }
    if node.children().is_some() {
        bail!("{source}: node '{}': does not take child nodes", node.name().value());
    }
    Ok(args)
}

fn as_string<'a>(v: &'a KdlValue, source: &str, node: &str) -> Result<&'a str> {
    v.as_string()
        .ok_or_else(|| anyhow!("{source}: node '{node}': expected a string"))
}

fn as_i64(v: &KdlValue, source: &str, node: &str) -> Result<i64> {
    match v {
        KdlValue::Integer(i) => i64::try_from(*i)
            .map_err(|_| anyhow!("{source}: node '{node}': integer out of range")),
        KdlValue::String(s) => s
            .parse::<i64>()
            .map_err(|_| anyhow!("{source}: node '{node}': expected an integer")),
        _ => bail!("{source}: node '{node}': expected an integer"),
    }
}

fn as_f64(v: &KdlValue, source: &str, node: &str) -> Result<f64> {
    match v {
        KdlValue::Integer(i) => Ok(*i as f64),
        KdlValue::Float(f) => Ok(*f),
        KdlValue::String(s) => s
            .parse::<f64>()
            .map_err(|_| anyhow!("{source}: node '{node}': expected a number")),
        _ => bail!("{source}: node '{node}': expected a number"),
    }
}

fn as_bool(v: &KdlValue, source: &str, node: &str) -> Result<bool> {
    match v {
        KdlValue::Bool(b) => Ok(*b),
        KdlValue::String(s) => parse_bool_value(s)
            .ok_or_else(|| anyhow!("{source}: node '{node}': expected #true or #false")),
        _ => bail!("{source}: node '{node}': expected #true or #false"),
    }
}

fn as_text(v: &KdlValue, source: &str, node: &str) -> Result<String> {
    match v {
        KdlValue::String(s) => Ok(s.clone()),
        KdlValue::Integer(i) => Ok(i.to_string()),
        _ => bail!("{source}: node '{node}': expected a string or integer"),
    }
}

fn apply_size(o: &mut Options, value: &str, source: &str) -> Result<()> {
    let parse_part = |s: &str| -> Result<i32> {
        s.trim()
            .parse::<i32>()
            .map(|n| n.clamp(MIN_DIMENSION, MAX_DIMENSION))
            .map_err(|_| anyhow!("{source}: size expects WxH, e.g. \"480x1080\""))
    };
    if let Some(idx) = value.find(['x', 'X', '*']) {
        o.width = parse_part(&value[..idx])?;
        o.height = parse_part(&value[idx + 1..])?;
    } else {
        let side = parse_part(value)?;
        o.width = side;
        o.height = side;
    }
    Ok(())
}

fn set_source(o: &mut Options, value: &str, source: &str) -> Result<()> {
    if value != "web" && value != "official" {
        bail!("{source}: source must be \"web\" or \"official\"");
    }
    o.source = value.to_owned();
    Ok(())
}

fn apply_official_child(o: &mut Options, node: &KdlNode, source: &str) -> Result<()> {
    let args = node_args(node, source)?;
    let name = node.name().value();
    if args.len() != 1 {
        bail!("{source}: node 'official.{name}': expected one value");
    }
    match name {
        "access-key-id" => o.access_key_id = as_string(args[0], source, name)?.to_owned(),
        "access-key-secret" => o.access_key_secret = as_string(args[0], source, name)?.to_owned(),
        "identity-code" => o.identity_code = as_string(args[0], source, name)?.to_owned(),
        "project-id" => {
            let id = as_i64(args[0], source, name)?;
            if id <= 0 {
                bail!("{source}: node 'official.project-id': must be positive");
            }
            o.project_id = id;
        }
        _ => bail!("{source}: node 'official': unknown child node '{name}'"),
    }
    Ok(())
}

pub fn apply_config_text(o: &mut Options, text: &str, source: &str) -> Result<()> {
    let doc: KdlDocument = text
        .parse()
        .map_err(|e| anyhow!("{source}: KDL syntax error: {e}"))?;
    for node in doc.nodes() {
        let name = node.name().value();
        if name == "official" {
            if !node.entries().is_empty() {
                bail!("{source}: node 'official': takes only child nodes");
            }
            if let Some(children) = node.children() {
                for child in children.nodes() {
                    apply_official_child(o, child, source)?;
                }
            }
            continue;
        }
        // ipc was removed with the split CLI; an old config gets a clear message rather than
        // silently carrying a dead option.
        if name == "ipc" {
            bail!("{source}: node 'ipc' is no longer supported (the CLI is now built in)");
        }
        let args = node_args(node, source)?;
        if name == "font-file" {
            if args.len() != 1 {
                bail!("{source}: node 'font-file': expected one value");
            }
            o.font_files
                .push(as_string(args[0], source, name)?.to_owned());
            continue;
        }
        if name == "ws" {
            if args.is_empty() {
                o.ws_port = 8765;
                continue;
            }
            if args.len() != 1 {
                bail!("{source}: node 'ws': expected zero or one value");
            }
            match args[0] {
                KdlValue::Bool(b) => o.ws_port = if *b { 8765 } else { 0 },
                v => {
                    let n = as_i64(v, source, name)?;
                    if !(0..=65535).contains(&n) {
                        bail!("{source}: node 'ws': port out of range");
                    }
                    o.ws_port = n as u16;
                }
            }
            continue;
        }
        if name == "tui" {
            if args.len() != 1 {
                bail!("{source}: node 'tui': expected one boolean");
            }
            o.tui = as_bool(args[0], source, name)?;
            continue;
        }
        if name == "overlay" {
            if args.len() != 1 {
                bail!("{source}: node 'overlay': expected one boolean");
            }
            o.overlay = as_bool(args[0], source, name)?;
            continue;
        }
        if args.len() != 1 {
            bail!(
                "{source}: node '{name}': expected 1 value, got {}",
                args.len()
            );
        }
        let v = args[0];
        match name {
            "room" => o.room = as_text(v, source, name)?,
            "source" => set_source(o, as_string(v, source, name)?, source)?,
            "cookie" => o.cookie = as_string(v, source, name)?.to_owned(),
            "cookie-file" => o.cookie_file = as_string(v, source, name)?.to_owned(),
            "font" => o.font = as_string(v, source, name)?.to_owned(),
            "font-size" => {
                o.font_size = as_f64(v, source, name)?.clamp(8.0, 200.0);
            }
            "card-font-size" => {
                o.card_font_size = as_f64(v, source, name)?.clamp(8.0, 200.0);
            }
            "entry-merge" => {
                o.entry_merge_ms = as_i64(v, source, name)?.clamp(0, MAX_MERGE_MS);
            }
            "gift-merge" => {
                o.gift_merge_ms = as_i64(v, source, name)?.clamp(0, MAX_MERGE_MS);
            }
            "node" => o.node = as_string(v, source, name)?.to_owned(),
            "desc" => o.desc = as_string(v, source, name)?.to_owned(),
            "size" => apply_size(o, as_string(v, source, name)?, source)?,
            "fps" => o.fps = as_i64(v, source, name)?.clamp(1, i64::from(MAX_FPS)) as i32,
            "dump" => o.dump = as_string(v, source, name)?.to_owned(),
            "count" => {
                o.count = as_i64(v, source, name)?.clamp(0, i64::from(i32::MAX)) as i32;
            }
            "history" => {
                o.history_rows = as_i64(v, source, name)?.clamp(0, 20000) as i32;
            }
            "history-file" => o.history_file = as_string(v, source, name)?.to_owned(),
            "history-label" => o.history_label = Some(as_string(v, source, name)?.to_owned()),
            "ws-rtf" => o.ws_rtf = as_bool(v, source, name)?,
            "seconds" => {
                o.seconds = as_i64(v, source, name)?.clamp(0, i64::from(i32::MAX)) as i32;
            }
            "demo" => o.demo = as_bool(v, source, name)?,
            "verbose" => o.verbose = as_bool(v, source, name)?,
            _ => bail!("{source}: unknown config node '{name}'"),
        }
    }
    Ok(())
}

pub fn apply_config_file(o: &mut Options, path: &str, must_exist: bool) -> Result<()> {
    match fs::read_to_string(path) {
        Ok(text) => {
            apply_config_text(o, &text, path)?;
            o.config_path = path.to_owned();
            Ok(())
        }
        Err(e) if !must_exist && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow!("cannot read config file {path}: {e}")),
    }
}

fn env_str(name: &str) -> Option<String> {
    env::var(format!("PW_LIVE_DANMAKU_{name}")).ok()
}

fn env_i64(name: &str, value: &str) -> Result<i64> {
    value
        .parse::<i64>()
        .map_err(|_| anyhow!("environment variable PW_LIVE_DANMAKU_{name}: expected an integer"))
}

fn env_bool(name: &str, value: &str) -> Result<bool> {
    parse_bool_value(value).ok_or_else(|| {
        anyhow!("environment variable PW_LIVE_DANMAKU_{name}: expected a boolean")
    })
}

pub fn apply_env(o: &mut Options) -> Result<()> {
    if let Some(v) = env_str("ROOM") {
        o.room = v;
    }
    if let Some(v) = env_str("SOURCE") {
        set_source(o, &v, "environment")?;
    }
    let cookie = env_str("COOKIE");
    let cookie_file = env_str("COOKIE_FILE");
    if let Some(v) = &cookie {
        o.cookie = v.clone();
    }
    if let Some(v) = &cookie_file {
        o.cookie_file = v.clone();
    }
    if cookie.is_some() && cookie_file.is_none() {
        o.cookie_file.clear();
    }
    if cookie_file.is_some() && cookie.is_none() {
        o.cookie.clear();
    }
    if let Some(v) = env_str("ACCESS_KEY_ID") {
        o.access_key_id = v;
    }
    if let Some(v) = env_str("ACCESS_KEY_SECRET") {
        o.access_key_secret = v;
    }
    if let Some(v) = env_str("IDENTITY_CODE") {
        o.identity_code = v;
    }
    if let Some(v) = env_str("PROJECT_ID") {
        let n = env_i64("PROJECT_ID", &v)?;
        if n <= 0 {
            bail!("environment variable PW_LIVE_DANMAKU_PROJECT_ID: must be positive");
        }
        o.project_id = n;
    }
    if let Some(v) = env_str("FONT") {
        o.font = v;
    }
    if let Some(v) = env_str("FONT_SIZE") {
        o.font_size = v
            .parse::<f64>()
            .map_err(|_| anyhow!("PW_LIVE_DANMAKU_FONT_SIZE: expected a number"))?
            .clamp(8.0, 200.0);
    }
    if let Some(v) = env_str("CARD_FONT_SIZE") {
        o.card_font_size = v
            .parse::<f64>()
            .map_err(|_| anyhow!("PW_LIVE_DANMAKU_CARD_FONT_SIZE: expected a number"))?
            .clamp(8.0, 200.0);
    }
    if let Some(v) = env_str("FONT_FILE") {
        o.font_files = v
            .split(':')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(v) = env_str("ENTRY_MERGE") {
        let n = env_i64("ENTRY_MERGE", &v)?;
        if n < 0 {
            bail!("PW_LIVE_DANMAKU_ENTRY_MERGE: must not be negative");
        }
        o.entry_merge_ms = n.min(MAX_MERGE_MS);
    }
    if let Some(v) = env_str("GIFT_MERGE") {
        let n = env_i64("GIFT_MERGE", &v)?;
        if n < 0 {
            bail!("PW_LIVE_DANMAKU_GIFT_MERGE: must not be negative");
        }
        o.gift_merge_ms = n.min(MAX_MERGE_MS);
    }
    if let Some(v) = env_str("NODE") {
        o.node = v;
    }
    if let Some(v) = env_str("DESC") {
        o.desc = v;
    }
    if let Some(v) = env_str("SIZE") {
        apply_size(o, &v, "environment")?;
    }
    if let Some(v) = env_str("FPS") {
        o.fps = env_i64("FPS", &v)?.clamp(1, i64::from(MAX_FPS)) as i32;
    }
    if let Some(v) = env_str("DUMP") {
        o.dump = v;
    }
    if let Some(v) = env_str("COUNT") {
        o.count = env_i64("COUNT", &v)?.clamp(0, i64::from(i32::MAX)) as i32;
    }
    if let Some(v) = env_str("HISTORY") {
        o.history_rows = env_i64("HISTORY", &v)?.clamp(0, 20000) as i32;
    }
    if let Some(v) = env_str("HISTORY_FILE") {
        o.history_file = v;
    }
    if let Some(v) = env_str("HISTORY_LABEL") {
        o.history_label = Some(v);
    }
    if let Some(v) = env_str("WS") {
        if let Some(b) = parse_bool_value(&v) {
            o.ws_port = if b { 8765 } else { 0 };
        } else {
            let n: i64 = v
                .parse()
                .map_err(|_| anyhow!("PW_LIVE_DANMAKU_WS: expected a port or boolean"))?;
            if !(0..=65535).contains(&n) {
                bail!("PW_LIVE_DANMAKU_WS: port out of range");
            }
            o.ws_port = n as u16;
        }
    }
    if let Some(v) = env_str("WS_RTF") {
        o.ws_rtf = env_bool("WS_RTF", &v)?;
    }
    if let Some(v) = env_str("TUI") {
        o.tui = env_bool("TUI", &v)?;
    }
    if let Some(v) = env_str("OVERLAY") {
        o.overlay = env_bool("OVERLAY", &v)?;
    }
    if let Some(v) = env_str("NO_IMAGES") {
        if env_bool("NO_IMAGES", &v)? {
            o.tui_images = false;
        }
    }
    if let Some(v) = env_str("MAX_MESSAGES") {
        o.max_messages = env_i64("MAX_MESSAGES", &v)?.max(1) as usize;
    }
    if let Some(v) = env_str("SECONDS") {
        o.seconds = env_i64("SECONDS", &v)?.clamp(0, i64::from(i32::MAX)) as i32;
    }
    if let Some(v) = env_str("DEMO") {
        o.demo = env_bool("DEMO", &v)?;
    }
    if let Some(v) = env_str("VERBOSE") {
        o.verbose = env_bool("VERBOSE", &v)?;
    }
    Ok(())
}

pub fn apply_cli(o: &mut Options, cli: &Cli) -> Result<()> {
    if let Some(v) = &cli.room {
        o.room = v.clone();
    }
    if let Some(v) = &cli.source {
        set_source(o, v, "argument")?;
    }
    if let Some(v) = &cli.cookie {
        o.cookie = v.clone();
        if cli.cookie_file.is_none() {
            o.cookie_file.clear();
        }
    }
    if let Some(v) = &cli.cookie_file {
        o.cookie_file = v.clone();
        if cli.cookie.is_none() {
            o.cookie.clear();
        }
    }
    if let Some(v) = &cli.access_key_id {
        o.access_key_id = v.clone();
    }
    if let Some(v) = &cli.access_key_secret {
        o.access_key_secret = v.clone();
    }
    if let Some(v) = &cli.project_id {
        let n: i64 = v
            .parse()
            .map_err(|_| anyhow!("--project-id must be a positive integer"))?;
        if n <= 0 {
            bail!("--project-id must be a positive integer");
        }
        o.project_id = n;
    }
    if let Some(v) = &cli.identity_code {
        o.identity_code = v.clone();
    }
    if let Some(v) = &cli.font {
        o.font = v.clone();
    }
    if let Some(v) = cli.font_size {
        o.font_size = v.clamp(8.0, 200.0);
    }
    if let Some(v) = cli.card_font_size {
        o.card_font_size = v.clamp(8.0, 200.0);
    }
    if !cli.font_file.is_empty() {
        o.font_files = cli.font_file.clone();
    }
    if let Some(v) = cli.entry_merge {
        o.entry_merge_ms = v.clamp(0, MAX_MERGE_MS);
    }
    if let Some(v) = cli.gift_merge {
        o.gift_merge_ms = v.clamp(0, MAX_MERGE_MS);
    }
    if let Some(v) = &cli.node {
        o.node = v.clone();
    }
    if let Some(v) = &cli.desc {
        o.desc = v.clone();
    }
    if let Some(v) = &cli.size {
        apply_size(o, v, "argument")?;
    }
    if let Some(v) = cli.fps {
        o.fps = v.clamp(1, MAX_FPS);
    }
    if let Some(v) = &cli.dump {
        o.dump = v.clone();
    }
    if let Some(v) = cli.count {
        o.count = v.clamp(0, i32::MAX);
    }
    if let Some(v) = cli.history {
        o.history_rows = v.clamp(0, 20000);
    }
    if let Some(v) = &cli.history_file {
        o.history_file = v.clone();
    }
    if let Some(v) = &cli.history_label {
        o.history_label = Some(v.clone());
    }
    if let Some(v) = cli.ws {
        o.ws_port = v;
    }
    if cli.ws_rtf {
        o.ws_rtf = true;
    }
    if let Some(v) = cli.seconds {
        o.seconds = v.clamp(0, i32::MAX);
    }
    if cli.demo {
        o.demo = true;
    }
    if cli.verbose {
        o.verbose = true;
    }
    if cli.tui {
        o.tui = true;
    }
    if cli.overlay {
        o.overlay = true;
    }
    if cli.no_images {
        o.tui_images = false;
    }
    if let Some(v) = cli.max_messages {
        o.max_messages = v.max(1);
    }
    Ok(())
}

pub fn load(cli: &Cli) -> Result<Options> {
    let mut o = Options::default();
    let explicit = cli.config.clone().or_else(|| env_str("CONFIG"));
    let (path, must_exist) = match explicit {
        Some(p) => {
            if p.is_empty() {
                bail!("--config / PW_LIVE_DANMAKU_CONFIG: path must not be empty");
            }
            (p, true)
        }
        None => (default_config_path(), false),
    };
    if !path.is_empty() {
        let path = expand_tilde(&path);
        apply_config_file(&mut o, &path, must_exist)?;
    }
    apply_env(&mut o)?;
    apply_cli(&mut o, cli)?;
    if cli.cookie.is_some() {
        eprintln!("[warn] --cookie is visible in ps(1); prefer --cookie-file");
    }
    if cli.access_key_secret.is_some() {
        eprintln!(
            "[warn] --access-key-secret is visible in ps(1); prefer the config file or environment"
        );
    }
    // TUI-centric default; --overlay alone means overlay only, both flags mean both.
    if !o.tui && !o.overlay {
        o.tui = true;
    }
    if o.source != "web" && o.source != "official" {
        bail!("source must be \"web\" or \"official\"");
    }
    if !o.demo {
        if o.source == "web" && o.room.is_empty() {
            bail!("--room is required for --source web, or --demo for offline layout");
        }
        if o.source == "official"
            && (o.access_key_id.is_empty()
                || o.access_key_secret.is_empty()
                || o.project_id <= 0
                || o.identity_code.is_empty())
        {
            bail!("--source official requires access-key-id, access-key-secret, project-id and identity-code");
        }
    }
    if o.ws_rtf && o.ws_port == 0 {
        bail!("--ws-rtf applies to the --ws feed; add --ws, optionally with a port");
    }
    if !o.cookie.is_empty() && !o.cookie_file.is_empty() {
        bail!("--cookie and --cookie-file are mutually exclusive");
    }
    if o.source != "official" && !o.cookie_file.is_empty() {
        let path = expand_tilde(&o.cookie_file);
        match fs::read_to_string(&path) {
            Ok(mut text) => {
                while text.ends_with(['\n', '\r']) {
                    text.pop();
                }
                o.cookie = text;
                o.cookie_file = path;
            }
            Err(e) => bail!("cannot read cookie file {path}: {e}"),
        }
    }
    if !o.history_file.is_empty() {
        o.history_file = expand_tilde(&o.history_file);
    }
    Ok(o)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_size_and_fps_are_bounded() {
        let mut o = Options::default();
        apply_config_text(
            &mut o,
            "size \"999999x1\"\nfps 999999\ncount 9999999999999\nentry-merge 999999999999\ngift-merge 999999999999\n",
            "test",
        )
        .unwrap();
        assert_eq!(o.width, MAX_DIMENSION);
        assert_eq!(o.height, MIN_DIMENSION);
        assert_eq!(o.fps, MAX_FPS);
        assert_eq!(o.count, i32::MAX);
        assert_eq!(o.entry_merge_ms, MAX_MERGE_MS);
        assert_eq!(o.gift_merge_ms, MAX_MERGE_MS);
    }
}
