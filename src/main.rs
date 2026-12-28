use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use mc_launcher_core::{auth::microsoft_account as auth, prelude::*};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use zip::ZipArchive;

#[derive(Parser)]
#[command(version, about = "Install and launch an isolated Modrinth modpack")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Show the pack's Minecraft version, loader, and client file count.
    Inspect { pack: PathBuf },
    /// Install or safely update an instance.
    Install { pack: PathBuf, instance: PathBuf },
    /// Sign in with Microsoft and launch the installed instance.
    Launch {
        instance: PathBuf,
        /// Microsoft application (client) ID enabled for Minecraft authentication.
        #[arg(long, env = "MMB_CLIENT_ID")]
        client_id: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pack {
    format_version: u32,
    game: String,
    name: String,
    version_id: String,
    dependencies: BTreeMap<String, String>,
    files: Vec<PackFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackFile {
    path: String,
    hashes: BTreeMap<String, String>,
    downloads: Vec<String>,
    file_size: u64,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
struct State {
    version_id: String,
    files: BTreeMap<String, String>,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Commands::Inspect { pack } => {
            let mut archive = open_pack(&pack)?;
            let pack = read_pack(&mut archive)?;
            let (minecraft, loader) = dependencies(&pack)?;
            println!("{} {}", pack.name, pack.version_id);
            println!("Minecraft: {minecraft}");
            println!("Loader: {}", loader.as_deref().unwrap_or("vanilla"));
            let count = pack.files.iter().try_fold(0, |count, file| -> Result<_> {
                Ok(count + usize::from(client_file(file)?))
            })?;
            println!("Required client files: {count}");
        }
        Commands::Install { pack, instance } => install(&pack, &instance)?,
        Commands::Launch {
            instance,
            client_id,
        } => launch(&instance, &client_id)?,
    }
    Ok(())
}

fn open_pack(path: &Path) -> Result<ZipArchive<File>> {
    ZipArchive::new(File::open(path).with_context(|| format!("Opening {}", path.display()))?)
        .context("Invalid modpack archive")
}

fn read_pack(archive: &mut ZipArchive<File>) -> Result<Pack> {
    let mut entry = archive
        .by_name("modrinth.index.json")
        .context("Missing modrinth.index.json")?;
    ensure!(
        entry.size() <= 16 * 1024 * 1024,
        "Modpack index is too large"
    );
    let pack: Pack = serde_json::from_reader(&mut entry).context("Invalid modpack index")?;
    ensure!(
        pack.format_version == 1 && pack.game == "minecraft",
        "Unsupported modpack format or game"
    );
    Ok(pack)
}

fn dependencies(pack: &Pack) -> Result<(&str, Option<String>)> {
    let mc = pack
        .dependencies
        .get("minecraft")
        .context("Missing Minecraft dependency")?;
    let mut loaders = Vec::new();
    for (name, version) in &pack.dependencies {
        ensure!(
            !version.is_empty()
                && version != "."
                && version != ".."
                && version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')),
            "Unsafe dependency version for {name}"
        );
        if name != "minecraft" {
            ensure!(
                matches!(
                    name.as_str(),
                    "fabric-loader" | "quilt-loader" | "forge" | "neoforge"
                ),
                "Unsupported dependency: {name}"
            );
            loaders.push(format!("{name} {version}"));
        }
    }
    ensure!(loaders.len() <= 1, "Multiple mod loaders are not supported");
    Ok((mc, loaders.pop()))
}

fn loader(pack: &Pack) -> Result<Option<LoaderSpec>> {
    dependencies(pack)?;
    Ok(pack.dependencies.iter().find_map(|(name, version)| {
        let version = LoaderVersion::Exact(version.clone());
        match name.as_str() {
            "fabric-loader" => Some(LoaderSpec::Fabric { version }),
            "quilt-loader" => Some(LoaderSpec::Quilt { version }),
            "forge" => Some(LoaderSpec::Forge { version }),
            "neoforge" => Some(LoaderSpec::NeoForge { version }),
            _ => None,
        }
    }))
}

fn client_file(file: &PackFile) -> Result<bool> {
    match file
        .env
        .get("client")
        .map(String::as_str)
        .unwrap_or("required")
    {
        "required" => Ok(true),
        "optional" | "unsupported" => Ok(false),
        value => bail!("Unknown client environment: {value}"),
    }
}

// Modpack paths are slash-separated regardless of host platform.
fn safe_path(value: &str) -> Result<PathBuf> {
    ensure!(
        !value.is_empty() && !value.contains('\\') && !value.contains(':'),
        "Unsafe path: {value}"
    );
    let mut path = PathBuf::new();
    for part in value.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' ']),
            "Unsafe path: {value}"
        );
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        ensure!(
            !matches!(
                stem.as_str(),
                "CON"
                    | "PRN"
                    | "AUX"
                    | "NUL"
                    | "COM1"
                    | "COM2"
                    | "COM3"
                    | "COM4"
                    | "COM5"
                    | "COM6"
                    | "COM7"
                    | "COM8"
                    | "COM9"
                    | "LPT1"
                    | "LPT2"
                    | "LPT3"
                    | "LPT4"
                    | "LPT5"
                    | "LPT6"
                    | "LPT7"
                    | "LPT8"
                    | "LPT9"
            ),
            "Unsafe path: {value}"
        );
        ensure!(
            !part
                .chars()
                .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*')),
            "Unsafe path: {value}"
        );
        path.push(part);
    }
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_))),
        "Unsafe path: {value}"
    );
    Ok(path)
}

fn checked_target(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = safe_path(relative)?;
    let mut current = root.to_path_buf();
    for part in path.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "Refusing symlink: {}",
                current.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(current)
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha512::new();
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn stage_pack<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    pack: &Pack,
    stage: &Path,
) -> Result<BTreeMap<String, String>> {
    let client = Client::builder()
        .user_agent("mmb/0.1.0")
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 || attempt.url().scheme() != "https" {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    let mut paths = BTreeMap::new();
    for file in &pack.files {
        if !client_file(file)? {
            continue;
        }
        let relative = safe_path(&file.path)?;
        ensure!(
            paths
                .insert(file.path.to_ascii_lowercase(), file.path.clone())
                .is_none(),
            "Duplicate file path: {}",
            file.path
        );
        let expected = file
            .hashes
            .get("sha512")
            .context("File is missing SHA-512")?;
        ensure!(
            expected.len() == 128 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid SHA-512 for {}",
            file.path
        );
        let target = stage.join(relative);
        fs::create_dir_all(target.parent().context("Missing parent")?)?;
        let mut errors = Vec::new();
        let mut success = false;
        for url in &file.downloads {
            let attempt = || -> Result<()> {
                let parsed = reqwest::Url::parse(url)?;
                ensure!(
                    parsed.scheme() == "https",
                    "Only HTTPS download URLs are accepted"
                );
                let mut response = client.get(parsed).send()?.error_for_status()?;
                let mut output = File::create(&target)?;
                let copied = io::copy(
                    &mut response.by_ref().take(file.file_size.saturating_add(1)),
                    &mut output,
                )?;
                ensure!(copied == file.file_size, "Incorrect file size");
                ensure!(
                    hash_file(&target)?.eq_ignore_ascii_case(expected),
                    "Checksum mismatch"
                );
                Ok(())
            };
            match attempt() {
                Ok(()) => {
                    success = true;
                    break;
                }
                Err(error) => errors.push(format!("{error:#}")),
            }
        }
        ensure!(
            success,
            "Could not download {}: {}",
            file.path,
            errors.join("; ")
        );
        println!("Downloaded {}", file.path);
    }
    // Generic overrides are applied first, followed by client-specific overrides.
    for prefix in ["overrides/", "client-overrides/"] {
        let mut layer = BTreeSet::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            let name = entry.name().to_owned();
            let Some(relative) = name.strip_prefix(prefix) else {
                continue;
            };
            if entry.is_dir() {
                continue;
            }
            ensure!(
                entry
                    .unix_mode()
                    .map(|m| m & 0o170000 != 0o120000)
                    .unwrap_or(true),
                "Symlink in archive: {name}"
            );
            ensure!(
                entry.size() <= 1024 * 1024 * 1024,
                "Override is too large: {name}"
            );
            let target = stage.join(safe_path(relative)?);
            let key = relative.to_ascii_lowercase();
            ensure!(layer.insert(key.clone()), "Duplicate override: {relative}");
            if let Some(previous) = paths.get(&key) {
                ensure!(
                    previous == relative,
                    "Conflicting path capitalization: {relative}"
                );
            }
            fs::create_dir_all(target.parent().context("Missing parent")?)?;
            io::copy(&mut entry, &mut File::create(&target)?)?;
            paths.insert(key, relative.to_owned());
        }
    }
    let mut files = BTreeMap::new();
    fn collect(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                collect(root, &path, files)?;
            } else {
                let name = path
                    .strip_prefix(root)?
                    .to_str()
                    .context("Non-UTF-8 path")?
                    .replace('\\', "/");
                files.insert(name, hash_file(&path)?);
            }
        }
        Ok(())
    }
    collect(stage, stage, &mut files)?;
    Ok(files)
}

fn install(pack_path: &Path, instance: &Path) -> Result<()> {
    let mut archive = open_pack(pack_path)?;
    let pack = read_pack(&mut archive)?;
    let (minecraft, _) = dependencies(&pack)?;
    let loader = loader(&pack)?;
    let java = Command::new("java")
        .arg("-version")
        .status()
        .context("Java is required on PATH before installation")?;
    ensure!(java.success(), "Java could not run successfully");
    fs::create_dir_all(instance)?;
    let root = dunce::canonicalize(instance)?;
    let game = root.join("game");
    fs::create_dir_all(&game)?;
    ensure!(
        !fs::symlink_metadata(&game)?.file_type().is_symlink(),
        "Game directory cannot be a symlink"
    );
    let state_path = root.join("mmb-state.json");
    let old: Option<State> = match fs::read(&state_path) {
        Ok(data) => Some(serde_json::from_slice(&data).context("Invalid existing instance state")?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let stage = tempfile::tempdir_in(&root)?;
    println!("Downloading {} {}...", pack.name, pack.version_id);
    let files = stage_pack(&mut archive, &pack, stage.path())?;
    let empty = BTreeMap::new();
    let old_files = old.as_ref().map(|s| &s.files).unwrap_or(&empty);
    check_update(&game, old_files, &files)?;
    println!("Installing Minecraft and its loader (Java must be on PATH)...");
    let minecraft_dir = root.join("minecraft");
    if matches!(
        loader,
        Some(LoaderSpec::Forge { .. } | LoaderSpec::NeoForge { .. })
    ) {
        ensure_launcher_profile(&minecraft_dir)?;
    }
    let launcher = Launcher::new(minecraft_dir);
    let result = launcher.install(InstallRequest {
        minecraft_version: minecraft.to_owned(),
        loader,
        java: JavaInstallPolicy::Auto,
    })?;
    // Recheck after the potentially lengthy Minecraft installation.
    check_update(&game, old_files, &files)?;
    for name in old_files.keys().filter(|name| !files.contains_key(*name)) {
        let target = checked_target(&game, name)?;
        if target.exists() {
            fs::remove_file(target)?;
        }
    }
    for name in files.keys() {
        let target = checked_target(&game, name)?;
        fs::create_dir_all(target.parent().context("Missing parent")?)?;
        fs::copy(stage.path().join(safe_path(name)?), target)?;
    }
    let state = State {
        version_id: result.version_id,
        files,
    };
    let mut temp = tempfile::NamedTempFile::new_in(&root)?;
    serde_json::to_writer_pretty(&mut temp, &state)?;
    temp.flush()?;
    temp.persist(&state_path).map_err(|e| e.error)?;
    println!(
        "Installed {} {} in {}",
        pack.name,
        pack.version_id,
        root.display()
    );
    Ok(())
}

fn ensure_launcher_profile(minecraft_dir: &Path) -> Result<()> {
    fs::create_dir_all(minecraft_dir)?;
    let profile = minecraft_dir.join("launcher_profiles.json");
    if profile.try_exists()?
        || minecraft_dir
            .join("launcher_profiles_microsoft_store.json")
            .try_exists()?
    {
        return Ok(());
    }
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&profile)
    {
        Ok(mut file) => {
            file.write_all(b"{\"profiles\":{}}")?;
            file.flush()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("Creating {}", profile.display())),
    }
    Ok(())
}

fn check_update(
    game: &Path,
    old_files: &BTreeMap<String, String>,
    files: &BTreeMap<String, String>,
) -> Result<()> {
    for (name, hash) in old_files {
        let target = checked_target(game, name)?;
        if target.exists() {
            ensure!(
                target.is_file() && hash_file(&target)? == *hash,
                "Locally modified pack file: {}. Back it up or restore it before updating.",
                target.display()
            );
        }
    }
    for (name, hash) in files {
        let target = checked_target(game, name)?;
        if target.exists() && !old_files.contains_key(name) {
            ensure!(
                target.is_file() && hash_file(&target)? == *hash,
                "Unmanaged file would be overwritten: {}",
                target.display()
            );
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    message: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct MinecraftToken {
    access_token: String,
}

#[derive(Deserialize)]
struct MinecraftProfile {
    id: String,
    name: String,
}

fn decode_service_response<T: serde::de::DeserializeOwned>(
    status: reqwest::StatusCode,
    body: &[u8],
    service: &str,
) -> Result<T> {
    if !status.is_success() {
        let error = serde_json::from_slice::<serde_json::Value>(body).ok();
        let code = error
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(|value| value.as_str())
            .unwrap_or("unknown_error");
        let message = error
            .as_ref()
            .and_then(|value| {
                value
                    .get("errorMessage")
                    .or_else(|| value.get("error_description"))
            })
            .and_then(|value| value.as_str())
            .unwrap_or("No further details provided");
        bail!("{service} failed ({status}): {code}: {message}");
    }
    serde_json::from_slice(body).with_context(|| format!("Invalid {service} response"))
}

fn decode_response<T: serde::de::DeserializeOwned>(
    response: reqwest::blocking::Response,
    service: &str,
) -> Result<T> {
    let status = response.status();
    let body = response
        .bytes()
        .with_context(|| format!("Reading {service} response"))?;
    decode_service_response(status, &body, service)
}

fn sign_in(client_id: &str) -> Result<Account> {
    let client = Client::builder().user_agent("mmb/0.1.0").build()?;
    let base = "https://login.microsoftonline.com/consumers/oauth2/v2.0";
    let device: DeviceCode = client
        .post(format!("{base}/devicecode"))
        .form(&[
            ("client_id", client_id),
            ("scope", "XboxLive.signin offline_access"),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    println!("{}", device.message);
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    let mut interval = device.interval.max(1);
    let token = loop {
        ensure!(Instant::now() < deadline, "Microsoft sign-in expired");
        thread::sleep(Duration::from_secs(interval));
        let response = client
            .post(format!("{base}/token"))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &device.device_code),
            ])
            .send()?;
        let status = response.status();
        let body: serde_json::Value = response.json()?;
        if status.is_success() {
            break body["access_token"]
                .as_str()
                .context("Missing Microsoft access token")?
                .to_owned();
        }
        match body["error"].as_str() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += 5;
                continue;
            }
            _ => bail!(
                "Microsoft sign-in failed: {}",
                body["error_description"]
                    .as_str()
                    .unwrap_or("unknown error")
            ),
        }
    };
    let xbl = auth::authenticate_with_xbl(&token).map_err(|e| anyhow!("{e}"))?;
    let userhash = &xbl
        .display_claims
        .xui
        .first()
        .context("Xbox response missing user hash")?
        .uhs;
    let xsts = auth::authenticate_with_xsts(&xbl.token)?;
    let minecraft: MinecraftToken = decode_response(
        client
            .post("https://api.minecraftservices.com/authentication/login_with_xbox")
            .json(&serde_json::json!({
                "identityToken": format!("XBL3.0 x={userhash};{}", xsts.token)
            }))
            .send()?,
        "Minecraft authentication",
    )?;
    let profile: MinecraftProfile = decode_response(
        client
            .get("https://api.minecraftservices.com/minecraft/profile")
            .bearer_auth(&minecraft.access_token)
            .send()?,
        "Minecraft profile",
    )?;
    ensure!(
        !profile.id.is_empty() && !profile.name.is_empty(),
        "Minecraft profile not found"
    );
    Ok(Account::Microsoft {
        username: profile.name,
        uuid: profile.id,
        access_token: minecraft.access_token,
    })
}

fn launch(instance: &Path, client_id: &str) -> Result<()> {
    let root = dunce::canonicalize(instance)?;
    let state: State = serde_json::from_reader(
        File::open(root.join("mmb-state.json")).context("Instance is not installed")?,
    )?;
    let launcher = Launcher::new(root.join("minecraft"));
    let version = launcher.load_version(&state.version_id)?;
    let account = sign_in(client_id)?;
    let cmd = launcher.build_launch_command_from_version(
        &version,
        LaunchOptions {
            account,
            game_directory: Some(root.join("game")),
            ..Default::default()
        },
    )?;
    let status = Command::new(&cmd.executable)
        .args(&cmd.args)
        .envs(cmd.env)
        .current_dir(cmd.working_dir)
        .status()
        .context("Starting Java")?;
    ensure!(status.success(), "Minecraft exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minecraft_login_decodes_minimal_success_and_service_errors() {
        let token: MinecraftToken = decode_service_response(
            reqwest::StatusCode::OK,
            br#"{"access_token":"example","token_type":"Bearer"}"#,
            "Minecraft authentication",
        )
        .unwrap();
        assert_eq!(token.access_token, "example");
        let error = decode_service_response::<MinecraftToken>(
            reqwest::StatusCode::UNAUTHORIZED,
            br#"{"error":"UNAUTHORIZED","errorMessage":"Application not permitted"}"#,
            "Minecraft authentication",
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("401"));
        assert!(error.contains("Application not permitted"));
    }

    #[test]
    fn creates_profile_without_overwriting_existing_profiles() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let minecraft = dir.path().join("minecraft");
        ensure_launcher_profile(&minecraft)?;
        let path = minecraft.join("launcher_profiles.json");
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert!(value["profiles"].is_object());
        fs::write(&path, "existing data")?;
        ensure_launcher_profile(&minecraft)?;
        assert_eq!(fs::read(&path)?, b"existing data");
        fs::remove_file(&path)?;
        fs::write(
            minecraft.join("launcher_profiles_microsoft_store.json"),
            "{}",
        )?;
        ensure_launcher_profile(&minecraft)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn rejects_unsafe_paths() {
        for path in [
            "../mods/x",
            "/mods/x",
            "mods\\x",
            "C:/x",
            "mods/CON.jar",
            "mods/x.",
        ] {
            assert!(safe_path(path).is_err(), "{path}");
        }

        assert_eq!(
            safe_path("mods/example.jar").unwrap(),
            PathBuf::from("mods").join("example.jar")
        );
    }

    #[cfg(windows)]
    #[test]
    fn canonical_instance_path_is_usable_by_java() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dunce::canonicalize(dir.path())?;
        assert!(
            !path.as_os_str().to_string_lossy().starts_with(r"\\?\"),
            "Java cannot load installer classes from this path"
        );
        Ok(())
    }

    #[test]
    fn respects_client_environment() {
        let make = |env| PackFile {
            path: "x".into(),
            hashes: BTreeMap::new(),
            downloads: vec![],
            file_size: 0,
            env,
        };
        assert!(client_file(&make(BTreeMap::new())).unwrap());
        assert!(!client_file(&make(BTreeMap::from([(
            "client".into(),
            "unsupported".into()
        )])))
        .unwrap());
        assert!(!client_file(&make(BTreeMap::from([(
            "client".into(),
            "optional".into()
        )])))
        .unwrap());
        assert!(client_file(&make(BTreeMap::from([("client".into(), "invalid".into())]))).is_err());
    }

    #[test]
    fn update_rejects_modified_and_unmanaged_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mod.jar");
        fs::write(&path, "original")?;
        let old = BTreeMap::from([("mod.jar".to_owned(), hash_file(&path)?)]);
        let new = BTreeMap::from([("mod.jar".to_owned(), "new hash".to_owned())]);
        check_update(dir.path(), &old, &new)?;
        fs::write(&path, "locally modified")?;
        assert!(check_update(dir.path(), &old, &new).is_err());
        assert!(check_update(dir.path(), &BTreeMap::new(), &new).is_err());
        Ok(())
    }

    #[test]
    fn client_override_wins_over_generic_override() -> Result<()> {
        let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for (name, contents) in [
            ("overrides/config/a.txt", "generic"),
            ("client-overrides/config/a.txt", "client"),
        ] {
            writer.start_file(name, zip::write::SimpleFileOptions::default())?;
            writer.write_all(contents.as_bytes())?;
        }
        let mut archive = ZipArchive::new(writer.finish()?)?;
        let stage = tempfile::tempdir()?;
        let pack = Pack {
            format_version: 1,
            game: "minecraft".into(),
            name: "test".into(),
            version_id: "1".into(),
            dependencies: BTreeMap::new(),
            files: vec![],
        };
        let files = stage_pack(&mut archive, &pack, stage.path())?;
        assert_eq!(
            fs::read(stage.path().join("config").join("a.txt"))?,
            b"client"
        );
        assert_eq!(files.len(), 1);
        Ok(())
    }
}
