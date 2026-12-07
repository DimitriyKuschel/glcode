use semver::Version;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current GLCode Plugin API version (matches `package glcode:plugin@0.1.0` in WIT).
pub const CURRENT_API_VERSION: &str = "0.1.0";

/// Minimum number of previous major API versions supported once the host reaches >= 1.0.
pub const SUPPORTED_PREVIOUS_MAJORS: u64 = 2;

/// Parse `CURRENT_API_VERSION` into a `semver::Version`.
pub fn current_api_version() -> Version {
    Version::parse(CURRENT_API_VERSION).expect("CURRENT_API_VERSION must be valid SemVer")
}

/// Compatibility outcome for a plugin's requested API version against the running host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApiCompatibility {
    /// Matches the host's current major API version.
    CurrentMajor,
    /// Supported via the N-1 / N-2 major compatibility layer.
    LegacyMajor { major_distance: u64 },
}

/// Incompatibility errors returned by [`check_api_compatibility`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApiVersionError {
    #[error("plugin requires newer host API {plugin_req}, but host provides {host_ver}")]
    HostTooOld {
        host_ver: Version,
        plugin_req: Version,
    },
    #[error(
        "plugin API {plugin_req} is too old for host {host_ver} (supported majors: >= {min_supported_major})"
    )]
    PluginTooOld {
        host_ver: Version,
        plugin_req: Version,
        min_supported_major: u64,
    },
    #[error("pre-1.0 plugin API {plugin_req} is incompatible with host API {host_ver}")]
    IncompatiblePreReleaseSeries {
        host_ver: Version,
        plugin_req: Version,
    },
}

/// Verify whether a plugin targeting `plugin_req` is compatible with a host running `host_ver`.
///
/// Rules (SemVer + the N-2 major compatibility window):
/// - While `host_ver` is `0.x.y`, minor versions are breaking: `plugin_req` must have
///   `major == 0`, `minor == host_ver.minor`, and `patch <= host_ver.patch` (and matching/older pre-release).
/// - Once `host_ver.major >= 1`:
///   - Pre-1.0 (`0.x`) plugins are rejected as unstable legacy APIs.
///   - Plugins requiring a future major (`plugin_req.major > host_ver.major`) are rejected.
///   - Within the same major version, `plugin_req` must not exceed `host_ver` (`minor`/`patch`).
///   - Older major versions are supported for at least [`SUPPORTED_PREVIOUS_MAJORS`] (2)
///     previous major releases (`host_ver.major - plugin_req.major <= 2`, with `plugin_req.major >= 1`).
pub fn check_api_compatibility(
    host_ver: &Version,
    plugin_req: &Version,
) -> Result<ApiCompatibility, ApiVersionError> {
    if host_ver.major == 0 {
        if plugin_req.major != 0 {
            return Err(ApiVersionError::HostTooOld {
                host_ver: host_ver.clone(),
                plugin_req: plugin_req.clone(),
            });
        }
        if plugin_req.minor != host_ver.minor {
            return if plugin_req.minor > host_ver.minor {
                Err(ApiVersionError::HostTooOld {
                    host_ver: host_ver.clone(),
                    plugin_req: plugin_req.clone(),
                })
            } else {
                Err(ApiVersionError::IncompatiblePreReleaseSeries {
                    host_ver: host_ver.clone(),
                    plugin_req: plugin_req.clone(),
                })
            };
        }
        if plugin_req.patch > host_ver.patch
            || (plugin_req.patch == host_ver.patch && plugin_req > host_ver)
        {
            return Err(ApiVersionError::HostTooOld {
                host_ver: host_ver.clone(),
                plugin_req: plugin_req.clone(),
            });
        }
        return Ok(ApiCompatibility::CurrentMajor);
    }

    // Host >= 1.0.0
    if plugin_req.major == 0 {
        return Err(ApiVersionError::IncompatiblePreReleaseSeries {
            host_ver: host_ver.clone(),
            plugin_req: plugin_req.clone(),
        });
    }

    if plugin_req.major > host_ver.major {
        return Err(ApiVersionError::HostTooOld {
            host_ver: host_ver.clone(),
            plugin_req: plugin_req.clone(),
        });
    }

    if plugin_req.major == host_ver.major {
        if (plugin_req.minor, plugin_req.patch) > (host_ver.minor, host_ver.patch)
            || ((plugin_req.minor, plugin_req.patch) == (host_ver.minor, host_ver.patch)
                && plugin_req > host_ver)
        {
            return Err(ApiVersionError::HostTooOld {
                host_ver: host_ver.clone(),
                plugin_req: plugin_req.clone(),
            });
        }
        return Ok(ApiCompatibility::CurrentMajor);
    }

    // Older major version: hosts support plugins built for >= 2 previous major releases.
    let major_distance = host_ver.major - plugin_req.major;
    if major_distance <= SUPPORTED_PREVIOUS_MAJORS {
        Ok(ApiCompatibility::LegacyMajor { major_distance })
    } else {
        let min_supported_major = host_ver
            .major
            .saturating_sub(SUPPORTED_PREVIOUS_MAJORS)
            .max(1);
        Err(ApiVersionError::PluginTooOld {
            host_ver: host_ver.clone(),
            plugin_req: plugin_req.clone(),
            min_supported_major,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_api_version_is_valid() {
        assert_eq!(current_api_version(), Version::new(0, 1, 0));
    }

    #[test]
    fn pre_one_zero_semver_rules() {
        let host = Version::new(0, 1, 2);
        assert_eq!(
            check_api_compatibility(&host, &Version::new(0, 1, 0)),
            Ok(ApiCompatibility::CurrentMajor)
        );
        assert_eq!(
            check_api_compatibility(&host, &Version::new(0, 1, 2)),
            Ok(ApiCompatibility::CurrentMajor)
        );
        assert!(matches!(
            check_api_compatibility(&host, &Version::new(0, 1, 3)),
            Err(ApiVersionError::HostTooOld { .. })
        ));
        assert!(matches!(
            check_api_compatibility(&host, &Version::new(0, 2, 0)),
            Err(ApiVersionError::HostTooOld { .. })
        ));
        assert!(matches!(
            check_api_compatibility(&Version::new(0, 2, 0), &Version::new(0, 1, 0)),
            Err(ApiVersionError::IncompatiblePreReleaseSeries { .. })
        ));
    }

    #[test]
    fn major_n_minus_two_compatibility_window() {
        let host_v3 = Version::new(3, 1, 0);
        assert_eq!(
            check_api_compatibility(&host_v3, &Version::new(3, 0, 5)),
            Ok(ApiCompatibility::CurrentMajor)
        );
        assert_eq!(
            check_api_compatibility(&host_v3, &Version::new(2, 9, 0)),
            Ok(ApiCompatibility::LegacyMajor { major_distance: 1 })
        );
        assert_eq!(
            check_api_compatibility(&host_v3, &Version::new(1, 4, 2)),
            Ok(ApiCompatibility::LegacyMajor { major_distance: 2 })
        );
        assert!(matches!(
            check_api_compatibility(&host_v3, &Version::new(3, 2, 0)),
            Err(ApiVersionError::HostTooOld { .. })
        ));
        assert!(matches!(
            check_api_compatibility(&host_v3, &Version::new(4, 0, 0)),
            Err(ApiVersionError::HostTooOld { .. })
        ));
        assert!(matches!(
            check_api_compatibility(&host_v3, &Version::new(0, 1, 0)),
            Err(ApiVersionError::IncompatiblePreReleaseSeries { .. })
        ));

        let host_v4 = Version::new(4, 0, 0);
        assert_eq!(
            check_api_compatibility(&host_v4, &Version::new(2, 5, 0)),
            Ok(ApiCompatibility::LegacyMajor { major_distance: 2 })
        );
        assert_eq!(
            check_api_compatibility(&host_v4, &Version::new(1, 0, 0)),
            Err(ApiVersionError::PluginTooOld {
                host_ver: Version::new(4, 0, 0),
                plugin_req: Version::new(1, 0, 0),
                min_supported_major: 2,
            })
        );
    }
}
