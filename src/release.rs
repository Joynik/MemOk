use serde::Deserialize;
use std::time::Duration;

const REPOSITORY: &str = "https://github.com/Joynik/MemOk";
const LATEST: &str = "https://api.github.com/repos/Joynik/MemOk/releases/latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

fn latest() -> Result<Option<Release>, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    match agent
        .get(LATEST)
        .header("User-Agent", "MemOk")
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(mut response) => Ok(Some(response.body_mut().read_json()?)),
        Err(ureq::Error::StatusCode(404)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn report(show_command: bool) {
    let installed = env!("CARGO_PKG_VERSION");
    println!("Installed: {installed}");
    match latest() {
        Ok(Some(release)) => {
            let tag = release.tag_name.as_str();
            if let (Some(remote), Some(local)) = (stable_version(tag), stable_version(installed)) {
                println!("Latest: {tag}");
                if remote > local {
                    println!("A newer release is available");
                    if show_command {
                        println!(
                            "For a Cargo installation: cargo install --git {REPOSITORY}.git --tag {tag} --locked"
                        );
                    } else {
                        println!("Run memok update for installation instructions");
                    }
                } else {
                    println!("MemOk is up to date");
                }
            } else {
                println!("GitHub did not return a recognized stable version tag");
            }
        }
        Ok(None) => println!("No public release found"),
        Err(_) => println!("Could not check GitHub releases"),
    }
    if show_command {
        println!("Release downloads: {REPOSITORY}/releases");
    }
}

fn stable_version(tag: &str) -> Option<[u64; 3]> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = version.split('.');
    let mut result = [0; 3];
    for number in &mut result {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

#[cfg(test)]
mod tests {
    use super::stable_version;

    #[test]
    fn orders_stable_tags_and_rejects_shell_metacharacters() {
        assert!(stable_version("v1.12.1").unwrap() > stable_version("1.9.30").unwrap());
        assert!(stable_version("1.2.3-rc.0").is_none());
        assert!(stable_version("1.2.3;echo").is_none());
        assert!(stable_version("01.2.3").is_none());
    }
}
