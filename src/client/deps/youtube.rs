//! Fetch the latest release of 'yt-dlp' from a GitHub repository.

use crate::client::deps::{Asset, Release, WantedRelease};
use crate::download::Fetcher;
use crate::error::{Error, Result};
use crate::utils::platform::Architecture;
use crate::utils::platform::Platform;
use std::fmt;

const BASE_ASSET_NAME: &str = "yt-dlp";

/// The GitHub fetcher is responsible for fetching the latest release of 'yt-dlp' from a GitHub repository.
/// It can also select the correct asset for the current platform and architecture.
///
/// # Example
///
/// ```rust, no_run
/// # use std::path::PathBuf;
/// # use yt_dlp::fetcher::deps::youtube::GitHubFetcher;
/// # #[tokio::main]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let fetcher = GitHubFetcher::new("yt-dlp", "yt-dlp");
/// let release = fetcher.fetch_release(None).await?;
///
/// let destination = PathBuf::from("yt-dlp");
/// release.download(destination).await?;
/// # Ok(())
/// # }
#[derive(Debug)]
pub struct GitHubFetcher {
    /// The owner or organization of the GitHub repository.
    owner: String,
    /// The name of the GitHub repository.
    repo: String,
}

impl fmt::Display for GitHubFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GitHubFetcher(owner={}, repo={})", self.owner, self.repo)
    }
}

impl GitHubFetcher {
    /// Create a new fetcher for the given GitHub repository.
    ///
    /// # Arguments
    ///
    /// * `owner` - The owner of the GitHub repository.
    /// * `repo` - The name of the GitHub repository.
    pub fn new(owner: impl AsRef<str>, repo: impl AsRef<str>) -> Self {
        Self {
            owner: owner.as_ref().to_string(),
            repo: repo.as_ref().to_string(),
        }
    }

    /// Fetch the latest release for the current platform.
    ///
    /// # Arguments
    ///
    /// * `auth_token` - An optional GitHub personal access token to authenticate the request.
    ///
    /// # Errors
    ///
    /// This function will return an error if the release could not be fetched or if no asset was found for the current platform.
    pub async fn fetch_release(&self, auth_token: Option<String>) -> Result<WantedRelease> {
        #[cfg(feature = "tracing")]
        tracing::debug!("Fetching latest release from {}/{}", self.owner, self.repo);

        let platform = Platform::detect();
        let architecture = Architecture::detect();

        self.fetch_release_for_platform(platform, architecture, auth_token)
            .await
    }

    /// Fetch the latest release for the given platform.
    ///
    /// # Arguments
    ///
    /// * `platform` - The platform to fetch the release for.
    /// * `architecture` - The architecture to fetch the release for.
    /// * `auth_token` - An optional GitHub personal access token to authenticate the request.
    ///
    /// # Errors
    ///
    /// This function will return an error if the release could not be fetched or if no asset was found for the given platform.
    pub async fn fetch_release_for_platform(
        &self,
        platform: Platform,
        architecture: Architecture,
        auth_token: Option<String>,
    ) -> Result<WantedRelease> {
        #[cfg(feature = "tracing")]
        tracing::debug!(
            "Fetching latest release for {}/{} for platform: {:?}, architecture: {:?}",
            self.owner,
            self.repo,
            platform,
            architecture
        );

        let expected_name = Self::expected_asset_name(&platform, &architecture).ok_or(
            Error::NoBinaryRelease {
                binary: "yt-dlp".to_string(),
                platform: platform.clone(),
                architecture: architecture.clone(),
            },
        )?;

        match self.fetch_latest_release(auth_token).await {
            Ok(release) => {
                if let Some(asset) = Self::select_asset(&platform, &architecture, &release) {
                    return Ok(WantedRelease {
                        name: asset.name.clone(),
                        url: asset.download_url.clone(),
                    });
                }
                Err(Error::NoBinaryRelease {
                    binary: "yt-dlp".to_string(),
                    platform,
                    architecture,
                })
            }
            Err(_) => {
                // Fallback to direct release redirect URL to bypass GitHub API unauthenticated rate limits.
                Ok(WantedRelease {
                    name: expected_name.to_string(),
                    url: format!(
                        "https://github.com/{}/{}/releases/latest/download/{}",
                        self.owner, self.repo, expected_name
                    ),
                })
            }
        }
    }

    /// Fetch the latest release of the GitHub repository.
    ///
    /// # Arguments
    ///
    /// * `auth_token` - An optional GitHub personal access token to authenticate the request.
    pub async fn fetch_latest_release(&self, auth_token: Option<String>) -> Result<Release> {
        #[cfg(feature = "tracing")]
        tracing::debug!("Fetching latest release for {}/{}", self.owner, self.repo);

        let url = format!(
            "https://api.github.com/repos/{}/{}/releases/latest",
            self.owner, self.repo
        );

        let fetcher = Fetcher::new(&url, None);
        let response = fetcher.fetch_json(auth_token).await?;

        let release: Release = serde_json::from_value(response)?;
        Ok(release)
    }

    /// Returns the exact expected GitHub release asset filename for the given platform and architecture.
    pub fn expected_asset_name(
        platform: &Platform,
        architecture: &Architecture,
    ) -> Option<&'static str> {
        match (platform, architecture) {
            (Platform::Windows, Architecture::X64) => Some("yt-dlp.exe"),
            (Platform::Windows, Architecture::X86) => Some("yt-dlp_x86.exe"),
            (Platform::Windows, Architecture::Aarch64) => Some("yt-dlp_arm64.exe"),
            (Platform::Linux, Architecture::X64) => Some("yt-dlp_linux"),
            (Platform::Linux, Architecture::Armv7l) => Some("yt-dlp_linux_armv7l.zip"),
            (Platform::Linux, Architecture::Aarch64) => Some("yt-dlp_linux_aarch64"),
            (Platform::Mac, _) => Some("yt-dlp_macos"),
            _ => None,
        }
    }

    /// Select the correct asset from the release for the given platform and architecture.
    ///
    /// # Arguments
    ///
    /// * `platform` - The platform to select the asset for.
    /// * `architecture` - The architecture to select the asset for.
    /// * `release` - The release to select the asset from.
    pub fn select_asset<'a>(
        platform: &Platform,
        architecture: &Architecture,
        release: &'a Release,
    ) -> Option<&'a Asset> {
        #[cfg(feature = "tracing")]
        tracing::debug!(
            "Selecting asset for platform: {:?}, architecture: {:?}",
            platform,
            architecture
        );

        let expected = Self::expected_asset_name(platform, architecture)?;
        release
            .assets
            .iter()
            .find(|asset| asset.name == expected)
            .or_else(|| {
                // Keep compatibility with forks that might name standalone binaries without suffix.
                release.assets.iter().find(|asset| {
                    asset.name == BASE_ASSET_NAME && !matches!(platform, Platform::Windows)
                })
            })
    }
}
