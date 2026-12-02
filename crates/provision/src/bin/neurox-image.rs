//! `neurox-image create --config neurox.toml --out neurox.qcow2` (spec §13):
//! builds a qcow2 with `neurox.toml` baked in at `/etc/neurox/neurox.toml`,
//! where first boot applies it without any cloud-init source. Needs Nix with
//! flakes on the build machine.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{bail, Context};
use clap::{Parser, Subcommand};
use neurox_core::system_config::SystemConfig;

/// Builds Neurox OS disk images.
#[derive(Debug, Parser)]
#[command(name = "neurox-image", version, about)]
struct Args {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Build a qcow2 image with neurox.toml baked in.
    Create {
        /// neurox.toml (validated; secrets are refused).
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
        /// Output file.
        #[arg(long, value_name = "FILE", default_value = "neurox.qcow2")]
        out: PathBuf,
        /// The Neurox flake (a path or a flake URL).
        #[arg(long, env = "NEUROX_FLAKE", default_value = ".")]
        flake: String,
    },
}

fn main() -> ExitCode {
    let Args {
        command: Cmd::Create { config, out, flake },
    } = Args::parse();
    match create(&config, &out, &flake) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("neurox-image: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// The flake reference as a Nix string literal body: local paths become
/// absolute; characters that could break out of the string are refused.
fn flake_ref(flake: &str) -> anyhow::Result<String> {
    let reference = if flake.contains(':') {
        flake.to_owned()
    } else {
        let path = std::fs::canonicalize(flake)
            .with_context(|| format!("flake directory {flake} not found"))?;
        if !path.join("flake.nix").is_file() {
            bail!("{} has no flake.nix (use --flake)", path.display());
        }
        path.to_string_lossy().into_owned()
    };
    if reference
        .chars()
        .any(|c| matches!(c, '"' | '\\' | '$' | '`') || c.is_control())
    {
        bail!("unsupported characters in the flake reference");
    }
    Ok(reference)
}

/// The Nix expression building the image.
fn expression(flake: &str, config: &Path) -> String {
    format!(
        "(builtins.getFlake \"{flake}\").lib.mkImage {{ config = builtins.path {{ path = \"{}\"; name = \"neurox.toml\"; }}; }}",
        config.display()
    )
}

fn create(config: &Path, out: &Path, flake: &str) -> anyhow::Result<()> {
    let text =
        std::fs::read_to_string(config).with_context(|| format!("reading {}", config.display()))?;
    SystemConfig::parse(&text).with_context(|| format!("{} is not valid", config.display()))?;
    let flake = flake_ref(flake)?;

    // A private copy with a fixed name: the image gets exactly what was
    // validated, even if the original changes meanwhile.
    let dir = std::env::temp_dir().join(format!("neurox-image-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let result = (|| {
        let copy = dir.join("neurox.toml");
        std::fs::write(&copy, &text)?;
        if copy
            .to_string_lossy()
            .chars()
            .any(|c| matches!(c, '"' | '\\' | '$' | '`') || c.is_control())
        {
            bail!("unsupported characters in the temporary directory (TMPDIR)");
        }
        let expr = expression(&flake, &copy);
        println!("building the image (this can take a while)…");
        let output = Command::new("nix")
            .args([
                "--extra-experimental-features",
                "nix-command flakes",
                "build",
                "--impure",
                "--no-link",
                "--print-out-paths",
                "--expr",
                &expr,
            ])
            .stderr(std::process::Stdio::inherit())
            .output()
            .context("running nix (is Nix installed?)")?;
        if !output.status.success() {
            bail!("nix build failed ({})", output.status);
        }
        let store_path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let image = Path::new(&store_path).join("neurox.qcow2");
        std::fs::copy(&image, out)
            .with_context(|| format!("copying {} to {}", image.display(), out.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o644))?;
        println!("{}", out.display());
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flake_refs() -> anyhow::Result<()> {
        assert_eq!(flake_ref("github:owner/neurox")?, "github:owner/neurox");
        assert!(flake_ref("github:x\"; builtins.abort \"").is_err());
        let dir = tempfile::tempdir()?;
        assert!(flake_ref(&dir.path().to_string_lossy()).is_err());
        std::fs::write(dir.path().join("flake.nix"), "{}")?;
        assert_eq!(
            flake_ref(&dir.path().to_string_lossy())?,
            std::fs::canonicalize(dir.path())?.to_string_lossy()
        );
        Ok(())
    }

    #[test]
    fn expression_calls_mk_image() {
        assert_eq!(
            expression("/src", Path::new("/tmp/x/neurox.toml")),
            "(builtins.getFlake \"/src\").lib.mkImage { config = builtins.path { path = \"/tmp/x/neurox.toml\"; name = \"neurox.toml\"; }; }"
        );
    }
}
