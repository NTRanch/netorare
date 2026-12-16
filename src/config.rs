//! XDG config file: `$XDG_CONFIG_HOME/netorare/netorare.toml`
//! (env-first; `~/.config` when `XDG_CONFIG_HOME` is unset or
//! empty), overridable by `--config <path>` or `$NETORARE_CONFIG`.
//!
//! Precedence for every setting: explicit flag/env override >
//! config file > compiled-in default. A missing file is not an
//! error — the compiled-in defaults apply, exactly the behaviour
//! the server had before the file existed. A present file that
//! cannot be parsed, or that carries an unknown key or a
//! wrongly-typed or out-of-bounds value, is a startup error
//! (fail closed): the binary checks [`load`] before serving, so
//! a config the operator wrote is never silently half-read.
//! Library read sites consult [`get`], which yields the loaded
//! config (or the defaults when nothing was loaded, e.g. in
//! unit tests).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The env var naming an explicit config file path.
pub const CONFIG_ENV: &str = "NETORARE_CONFIG";

/// Compiled-in defaults — the values the server ran with before
/// the config file existed.
pub const DEFAULT_RUN_DEADLINE_SECS: u64 = 3600;
pub const MAX_RUN_DEADLINE_SECS: u64 = 86_400;
pub const DEFAULT_RADAR_DEADLINE_SECS: u64 = 900;
pub const DEFAULT_GGUF_RADAR: &str = "/opt/gguf-radar/bin/gguf-radar";
pub const DEFAULT_MODEL_GATE: &str = "/opt/model-gate/bin/model_gate.py";
pub const DEFAULT_MODEL_GATE_DEADLINE_SECS: u64 = 1800;
pub const DEFAULT_NVIDIA_SMI: &str = "nvidia-smi";

/// Bounds: config values are operator input, so each numeric
/// setting carries an explicit sane range.
const DEADLINE_SECS_MAX: u64 = 7 * 86_400;

/// The server's behaviour settings, resolved from the config
/// file over the compiled-in defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Jobs root. `None` keeps the historical default:
    /// `$HOME/.local/share/netorare`.
    pub jobs_dir: Option<PathBuf>,
    /// The gguf-radar binary. `None` = the pinned estate
    /// install of record ([`DEFAULT_GGUF_RADAR`]).
    pub gguf_radar: Option<String>,
    /// The nvidia-smi programme. `None` = `"nvidia-smi"`.
    pub nvidia_smi: Option<String>,
    /// The model census root (TUI header). `None` = unset,
    /// exactly today's behaviour without `NETORARE_MODEL_DIR`.
    pub model_dir: Option<PathBuf>,
    /// The board's model-census root. `None` keeps the
    /// historical fall-through to the jobs root.
    pub models_dir: Option<PathBuf>,
    /// The estate model-gate programme. `None` = the installed
    /// gate of record ([`DEFAULT_MODEL_GATE`]).
    pub model_gate: Option<String>,
    /// Model-gate scan deadline, in seconds.
    pub model_gate_deadline_secs: u64,
    /// Default adapter/gate run deadline, in seconds.
    pub default_run_deadline_secs: u64,
    /// Ceiling a run deadline is clamped to, in seconds.
    pub max_run_deadline_secs: u64,
    /// gguf-radar scan deadline, in seconds.
    pub radar_deadline_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            jobs_dir: None,
            gguf_radar: None,
            nvidia_smi: None,
            model_dir: None,
            models_dir: None,
            model_gate: None,
            model_gate_deadline_secs: DEFAULT_MODEL_GATE_DEADLINE_SECS,
            default_run_deadline_secs: DEFAULT_RUN_DEADLINE_SECS,
            max_run_deadline_secs: MAX_RUN_DEADLINE_SECS,
            radar_deadline_secs: DEFAULT_RADAR_DEADLINE_SECS,
        }
    }
}

/// The config home: `$XDG_CONFIG_HOME` when set and non-empty,
/// else `$HOME/.config`, else a relative `.config` (the same
/// shape as the fathom resolver).
pub fn config_home(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(xdg) = xdg {
        if !xdg.is_empty() {
            return PathBuf::from(xdg);
        }
    }
    if let Some(home) = home {
        if !home.is_empty() {
            return PathBuf::from(home).join(".config");
        }
    }
    PathBuf::from(".config")
}

/// The default config file path: `$NETORARE_CONFIG` when set
/// and non-empty, else `<config home>/netorare/netorare.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os(CONFIG_ENV) {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    config_home(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"))
        .join("netorare")
        .join("netorare.toml")
}

fn get_string(table: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(format!("config key `{key}` must be a string, got {other:?}")),
    }
}

fn get_u64(table: &toml::Table, key: &str) -> Result<Option<u64>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::Integer(value)) if *value >= 0 => Ok(Some(*value as u64)),
        Some(other) => Err(format!(
            "config key `{key}` must be a non-negative integer, got {other:?}"
        )),
    }
}

impl Config {
    /// Load the config at `path`. A missing file yields the
    /// compiled-in defaults; any other read or parse failure is
    /// an error naming the path.
    pub fn load_path(path: &Path) -> Result<Config, String> {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Config::default());
            }
            Err(error) => {
                return Err(format!("cannot read config at {}: {error}", path.display()));
            }
        };
        Config::parse(&contents).map_err(|error| format!("config at {}: {error}", path.display()))
    }

    /// Parse config file contents. Unknown keys are refused:
    /// the file's schema is exactly the keys read here.
    pub fn parse(contents: &str) -> Result<Config, String> {
        let table: toml::Table = contents
            .parse()
            .map_err(|error| format!("unparseable TOML: {error}"))?;
        const KNOWN_KEYS: [&str; 10] = [
            "jobs_dir",
            "gguf_radar",
            "nvidia_smi",
            "model_dir",
            "models_dir",
            "model_gate",
            "model_gate_deadline_secs",
            "default_run_deadline_secs",
            "max_run_deadline_secs",
            "radar_deadline_secs",
        ];
        for key in table.keys() {
            if !KNOWN_KEYS.contains(&key.as_str()) {
                return Err(format!("unknown config key `{key}`"));
            }
        }
        let mut config = Config::default();
        if let Some(value) = get_string(&table, "jobs_dir")? {
            config.jobs_dir = Some(PathBuf::from(value));
        }
        if let Some(value) = get_string(&table, "gguf_radar")? {
            config.gguf_radar = Some(value);
        }
        if let Some(value) = get_string(&table, "nvidia_smi")? {
            config.nvidia_smi = Some(value);
        }
        if let Some(value) = get_string(&table, "model_dir")? {
            config.model_dir = Some(PathBuf::from(value));
        }
        if let Some(value) = get_string(&table, "models_dir")? {
            config.models_dir = Some(PathBuf::from(value));
        }
        if let Some(value) = get_string(&table, "model_gate")? {
            config.model_gate = Some(value);
        }
        if let Some(value) = get_u64(&table, "model_gate_deadline_secs")? {
            if value == 0 || value > DEADLINE_SECS_MAX {
                return Err(format!(
                    "config key `model_gate_deadline_secs` out of bounds (1..={DEADLINE_SECS_MAX}): {value}"
                ));
            }
            config.model_gate_deadline_secs = value;
        }
        if let Some(value) = get_u64(&table, "default_run_deadline_secs")? {
            if value == 0 || value > DEADLINE_SECS_MAX {
                return Err(format!(
                    "config key `default_run_deadline_secs` out of bounds (1..={DEADLINE_SECS_MAX}): {value}"
                ));
            }
            config.default_run_deadline_secs = value;
        }
        if let Some(value) = get_u64(&table, "max_run_deadline_secs")? {
            if value == 0 || value > DEADLINE_SECS_MAX {
                return Err(format!(
                    "config key `max_run_deadline_secs` out of bounds (1..={DEADLINE_SECS_MAX}): {value}"
                ));
            }
            config.max_run_deadline_secs = value;
        }
        if let Some(value) = get_u64(&table, "radar_deadline_secs")? {
            if value == 0 || value > DEADLINE_SECS_MAX {
                return Err(format!(
                    "config key `radar_deadline_secs` out of bounds (1..={DEADLINE_SECS_MAX}): {value}"
                ));
            }
            config.radar_deadline_secs = value;
        }
        Ok(config)
    }
}

static LOADED: OnceLock<Result<Config, String>> = OnceLock::new();
static PATH_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Name the config file explicitly (the binary's `--config`
/// flag). Must be called before the first [`load`]; a later
/// call is ignored.
pub fn set_config_path(path: PathBuf) {
    let _ = PATH_OVERRIDE.set(path);
}

/// Load (once) the resolved config file, failing closed on a
/// present-but-unreadable or malformed file. The binary calls
/// this at startup; the error is the operator's to fix.
pub fn load() -> Result<&'static Config, String> {
    let path = match PATH_OVERRIDE.get() {
        Some(path) => path.clone(),
        None => default_config_path(),
    };
    LOADED
        .get_or_init(|| Config::load_path(&path))
        .as_ref()
        .map_err(|error| error.clone())
}

/// The loaded config for library read sites. Falls back to the
/// compiled-in defaults when the load failed or never ran —
/// the binary's startup [`load`] check is the fail-closed
/// gate; this accessor never panics.
pub fn get() -> Config {
    match LOADED.get() {
        Some(Ok(config)) => config.clone(),
        _ => Config::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn config_home_prefers_xdg() {
        let home = config_home(
            Some(OsString::from("/xdg")),
            Some(OsString::from("/home/u")),
        );
        assert_eq!(home, PathBuf::from("/xdg"));
    }

    #[test]
    fn config_home_falls_back_to_home_dot_config() {
        let home = config_home(None, Some(OsString::from("/home/u")));
        assert_eq!(home, PathBuf::from("/home/u/.config"));
        let home = config_home(Some(OsString::new()), Some(OsString::from("/home/u")));
        assert_eq!(home, PathBuf::from("/home/u/.config"));
    }

    #[test]
    fn config_home_relative_fallback() {
        assert_eq!(config_home(None, None), PathBuf::from(".config"));
    }

    #[test]
    fn parse_empty_is_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn parse_full_seed() {
        let config = Config::parse(
            "jobs_dir = \"/jobs\"\ngguf_radar = \"/bin/radar\"\nnvidia_smi = \"/bin/smi\"\nmodel_dir = \"/models\"\nmodels_dir = \"/board-models\"\nmodel_gate = \"/bin/gate.py\"\nmodel_gate_deadline_secs = 900\ndefault_run_deadline_secs = 1800\nmax_run_deadline_secs = 43200\nradar_deadline_secs = 600\n",
        )
        .unwrap();
        assert_eq!(config.jobs_dir, Some(PathBuf::from("/jobs")));
        assert_eq!(config.gguf_radar, Some("/bin/radar".to_string()));
        assert_eq!(config.nvidia_smi, Some("/bin/smi".to_string()));
        assert_eq!(config.model_dir, Some(PathBuf::from("/models")));
        assert_eq!(config.models_dir, Some(PathBuf::from("/board-models")));
        assert_eq!(config.model_gate, Some("/bin/gate.py".to_string()));
        assert_eq!(config.model_gate_deadline_secs, 900);
        assert_eq!(config.default_run_deadline_secs, 1800);
        assert_eq!(config.max_run_deadline_secs, 43200);
        assert_eq!(config.radar_deadline_secs, 600);
    }

    #[test]
    fn parse_rejects_unknown_key() {
        assert!(Config::parse("bogus = 1\n").is_err());
    }

    #[test]
    fn parse_rejects_wrong_type_and_out_of_bounds() {
        assert!(Config::parse("jobs_dir = 3\n").is_err());
        assert!(Config::parse("default_run_deadline_secs = 0\n").is_err());
        assert!(Config::parse("radar_deadline_secs = -5\n").is_err());
    }

    #[test]
    fn load_missing_file_is_defaults() {
        let config = Config::load_path(Path::new("/nonexistent/netorare.toml")).unwrap();
        assert_eq!(config, Config::default());
    }
}
