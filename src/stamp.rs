//! Which build this is: the package version, plus the release lane, build
//! number and commit that the release workflow (`.github/workflows/release.yml`)
//! stamps in at compile time through the `LAJUSH_LANE`, `LAJUSH_BUILD` and
//! `LAJUSH_COMMIT` environment variables. A build without a valid lane is a
//! `dev` build, which never updates itself (see `crate::update`).

/// A release lane. An update reaches only builds of its own lane; `Release`
/// is the most stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Alpha,
    Beta,
    Release,
}

impl Lane {
    /// The lane named `text` (`alpha`, `beta` or `release`).
    pub fn parse(text: &str) -> Option<Lane> {
        match text {
            "alpha" => Some(Lane::Alpha),
            "beta" => Some(Lane::Beta),
            "release" => Some(Lane::Release),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Lane::Alpha => "alpha",
            Lane::Beta => "beta",
            Lane::Release => "release",
        }
    }
}

/// One release: its lane, version and build number (0 on the release lane,
/// whose tags carry none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Release {
    pub lane: Lane,
    pub version: [u64; 3],
    pub build: u64,
}

impl Release {
    /// Reads a release tag: `v1.2.3-alpha.7`, `v1.2.3-beta.7`, or `v1.2.3` on
    /// the release lane.
    pub fn from_tag(tag: &str) -> Option<Release> {
        let rest = tag.strip_prefix('v')?;
        let (version, lane, build) = match rest.split_once('-') {
            None => (rest, Lane::Release, 0),
            Some((version, suffix)) => {
                let (lane, build) = suffix.split_once('.')?;
                let lane = Lane::parse(lane).filter(|l| *l != Lane::Release)?;
                (version, lane, number(build)?)
            }
        };
        Some(Release { lane, version: parse_version(version)?, build })
    }

    /// The release's tag, as [`Release::from_tag`] reads it.
    pub fn tag(&self) -> String {
        let [major, minor, patch] = self.version;
        match self.lane {
            Lane::Release => format!("v{major}.{minor}.{patch}"),
            lane => format!("v{major}.{minor}.{patch}-{}.{}", lane.name(), self.build),
        }
    }

    /// Whether `other` is a later release on the same lane.
    pub fn is_older_than(&self, other: &Release) -> bool {
        self.lane == other.lane && (self.version, self.build) < (other.version, other.build)
    }
}

/// A decimal number with no sign and no leading zeros (other than `0`).
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

/// `1.2.3`.
fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let version = [number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?];
    parts.next().is_none().then_some(version)
}

/// This build, if the release workflow stamped it with a valid lane.
pub fn this_release() -> Option<Release> {
    stamped(option_env!("LAJUSH_LANE"), option_env!("LAJUSH_BUILD"))
}

fn stamped(lane: Option<&str>, build: Option<&str>) -> Option<Release> {
    let lane = Lane::parse(lane?)?;
    let version = parse_version(env!("CARGO_PKG_VERSION"))?;
    let build = if lane == Lane::Release { 0 } else { number(build?)? };
    Some(Release { lane, version, build })
}

/// What `lajush --version` prints: `lajush 0.0.1 (alpha 7, 1a2b3c4)`,
/// `lajush 0.0.1 (release, 1a2b3c4)` or `lajush 0.0.1 (dev)`.
pub fn version_line() -> String {
    line(this_release(), option_env!("LAJUSH_COMMIT"))
}

fn line(release: Option<Release>, commit: Option<&str>) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let commit = commit.map_or("unknown commit", |c| c.get(..7).unwrap_or(c));
    match release {
        None => format!("lajush {version} (dev)"),
        Some(Release { lane: Lane::Release, .. }) => format!("lajush {version} (release, {commit})"),
        Some(r) => format!("lajush {version} ({} {}, {commit})", r.lane.name(), r.build),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_name_lane_version_and_build() {
        let alpha = Release::from_tag("v0.0.1-alpha.7").unwrap();
        assert_eq!(alpha, Release { lane: Lane::Alpha, version: [0, 0, 1], build: 7 });
        assert_eq!(alpha.tag(), "v0.0.1-alpha.7");
        let release = Release::from_tag("v1.20.3").unwrap();
        assert_eq!(release, Release { lane: Lane::Release, version: [1, 20, 3], build: 0 });
        assert_eq!(release.tag(), "v1.20.3");
        for bad in [
            "0.0.1",
            "v0.0",
            "v0.0.1.2",
            "v0.0.1-gamma.1",
            "v0.0.1-release.1",
            "v0.0.1-alpha",
            "v0.0.1-alpha.x",
            "v01.0.1",
            "v0.0.1-beta.07",
            "v0.0.-1",
        ] {
            assert_eq!(Release::from_tag(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_later_releases_on_the_same_lane_are_newer() {
        let at = |tag| Release::from_tag(tag).unwrap();
        assert!(at("v0.0.1-alpha.7").is_older_than(&at("v0.0.1-alpha.8")));
        assert!(at("v0.0.1-alpha.70").is_older_than(&at("v0.0.2-alpha.1")));
        assert!(!at("v0.0.1-alpha.7").is_older_than(&at("v0.0.1-alpha.7")));
        assert!(!at("v0.0.2-alpha.1").is_older_than(&at("v0.0.1-alpha.9")));
        assert!(!at("v0.0.1-alpha.7").is_older_than(&at("v0.0.2-beta.1")));
        assert!(at("v0.0.1").is_older_than(&at("v0.1.0")));
    }

    #[test]
    fn the_stamp_decides_the_lane() {
        let v = parse_version(env!("CARGO_PKG_VERSION")).unwrap();
        assert_eq!(stamped(None, None), None);
        assert_eq!(stamped(Some("nightly"), Some("3")), None);
        assert_eq!(stamped(Some("alpha"), None), None);
        assert_eq!(stamped(Some("beta"), Some("3")), Some(Release { lane: Lane::Beta, version: v, build: 3 }));
        assert_eq!(stamped(Some("release"), None), Some(Release { lane: Lane::Release, version: v, build: 0 }));
    }

    #[test]
    fn version_lines() {
        let version = env!("CARGO_PKG_VERSION");
        let v = parse_version(version).unwrap();
        assert_eq!(line(None, None), format!("lajush {version} (dev)"));
        let alpha = Release { lane: Lane::Alpha, version: v, build: 7 };
        assert_eq!(line(Some(alpha), Some("1a2b3c4d5e")), format!("lajush {version} (alpha 7, 1a2b3c4)"));
        let release = Release { lane: Lane::Release, version: v, build: 0 };
        assert_eq!(line(Some(release), None), format!("lajush {version} (release, unknown commit)"));
    }
}
