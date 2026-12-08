//! Settings that vary per machine or client, read once at startup.
//!
//! Every value has a default and can be overridden by an environment
//! variable; a value that does not parse or is out of range is an error that
//! names the variable, never a silent fallback.

use std::time::Duration;

/// Validated runtime settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Largest frame between server and worker, in bytes (`LAJUSH_FRAME_LIMIT`).
    pub frame_limit: u32,
    /// Time a command may run before it is stopped (`LAJUSH_TIMEOUT_MS`).
    pub timeout: Duration,
    /// Most output bytes returned to the client per call (`LAJUSH_OUTPUT_CAP`).
    pub output_cap: usize,
    /// How long to wait for output pipes to close after a command ends
    /// (`LAJUSH_DRAIN_MS`); a background process holding them past this is
    /// reported, not waited for.
    pub drain: Duration,
}

/// A setting that could not be used.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// Smallest accepted frame limit: one output chunk must fit with room to spare.
pub const MIN_FRAME_LIMIT: u32 = 64 * 1024;

impl Default for Config {
    fn default() -> Self {
        Self {
            frame_limit: 16 * 1024 * 1024,
            timeout: Duration::from_secs(120),
            output_cap: 32 * 1024,
            drain: Duration::from_millis(200),
        }
    }
}

impl Config {
    /// Reads the settings from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads the settings through `lookup`, which returns a variable's value.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let d = Self::default();
        let frame_limit = number(&lookup, "LAJUSH_FRAME_LIMIT", u64::from(d.frame_limit), u64::from(MIN_FRAME_LIMIT))?;
        let frame_limit = u32::try_from(frame_limit).map_err(|_| {
            ConfigError(format!("LAJUSH_FRAME_LIMIT={frame_limit} is too large; the most is {}", u32::MAX))
        })?;
        Ok(Self {
            frame_limit,
            timeout: Duration::from_millis(number(&lookup, "LAJUSH_TIMEOUT_MS", d.timeout.as_millis() as u64, 1)?),
            output_cap: number(&lookup, "LAJUSH_OUTPUT_CAP", d.output_cap as u64, 1)? as usize,
            drain: Duration::from_millis(number(&lookup, "LAJUSH_DRAIN_MS", d.drain.as_millis() as u64, 0)?),
        })
    }
}

/// The whole number in `name`, `default` when unset; at least `min`.
fn number(lookup: &impl Fn(&str) -> Option<String>, name: &str, default: u64, min: u64) -> Result<u64, ConfigError> {
    let Some(raw) = lookup(name) else { return Ok(default) };
    match raw.trim().parse::<u64>() {
        Ok(n) if n >= min => Ok(n),
        Ok(_) => Err(ConfigError(format!("{name}={raw} is too small; the least is {min}"))),
        Err(_) => Err(ConfigError(format!("{name}={raw} is not a whole number"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        Config::from_lookup(|name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        assert_eq!(with(&[]), Ok(Config::default()));
    }

    #[test]
    fn every_value_can_be_overridden() {
        let c = with(&[
            ("LAJUSH_FRAME_LIMIT", "1048576"),
            ("LAJUSH_TIMEOUT_MS", "2500"),
            ("LAJUSH_OUTPUT_CAP", "4096"),
            ("LAJUSH_DRAIN_MS", "0"),
        ])
        .unwrap();
        assert_eq!(
            c,
            Config {
                frame_limit: 1_048_576,
                timeout: Duration::from_millis(2500),
                output_cap: 4096,
                drain: Duration::ZERO,
            }
        );
    }

    #[test]
    fn bad_values_name_the_variable() {
        for (var, value) in [
            ("LAJUSH_TIMEOUT_MS", "soon"),
            ("LAJUSH_TIMEOUT_MS", "0"),
            ("LAJUSH_OUTPUT_CAP", "-1"),
            ("LAJUSH_OUTPUT_CAP", "0"),
            ("LAJUSH_FRAME_LIMIT", "1024"),
            ("LAJUSH_FRAME_LIMIT", "99999999999"),
            ("LAJUSH_DRAIN_MS", ""),
        ] {
            let err = with(&[(var, value)]).unwrap_err();
            assert!(err.0.contains(var) && err.0.contains(value), "{var}={value}: {err}");
        }
    }
}
