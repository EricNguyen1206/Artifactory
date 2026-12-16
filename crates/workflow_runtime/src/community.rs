//! Local community package installation. A package is copied into a per-profile
//! directory under `<root>/.wu-community/<profile>/`, hashed, and resolved only
//! while the installed copy still matches its recorded digest. The digest of each
//! package is recorded in `record.json` beside the copy (not inside the hashed
//! tree); node kinds are found by scanning the records of the requesting profile.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;
use workflow_core::{
    Catalog,
    n8n::n8n_ports,
    validation::{CredentialField, CredentialFieldKind, CredentialType, Injection, NodeSchema},
};

const API_VERSION: u32 = 1;
const COMMUNITY_DIR: &str = ".wu-community";
const RECORD: &str = "record.json";
const PACKAGE: &str = "package";
const MAX_RECORD_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    depth: usize,
    file_bytes: u64,
    total_bytes: u64,
}

const LIMITS: Limits = Limits {
    files: 2000,
    depth: 16,
    file_bytes: 16 * 1024 * 1024,
    total_bytes: 64 * 1024 * 1024,
};

#[derive(Debug, Clone, PartialEq)]
pub struct PackageManifest {
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub nodes: Vec<PackageNode>,
    pub credentials: Vec<CredentialType>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageNode {
    pub name: String,
    /// The n8n node `type` string: `<package name>.<node name, first letter lowercased>`.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledNode {
    pub kind: String,
    pub package: String,
    pub version: String,
    /// Path of the node file relative to `root`.
    pub entry: String,
    /// The verified, read-only copy that is mounted into the sandbox.
    pub root: PathBuf,
    pub digest: String,
    pub credentials: Vec<CredentialType>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct CredentialDeclaration {
    name: String,
    inject: Inject,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Inject {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct RecordNode {
    name: String,
    kind: String,
    file: String,
}

#[derive(Serialize, Deserialize)]
struct Record {
    name: String,
    version: String,
    api_version: u32,
    digest: String,
    source: String,
    nodes: Vec<RecordNode>,
    credentials: Vec<CredentialDeclaration>,
}

/// Test helper: installed trees are read-only, so plain tempdir removal would leak them.
#[cfg(test)]
pub(crate) struct Cleanup(pub PathBuf);

#[cfg(test)]
impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Err(error) = remove_tree(&self.0.join(COMMUNITY_DIR)) {
            eprintln!("test cleanup failed: {error}");
        }
    }
}

struct FileEntry {
    relative: PathBuf,
    size: u64,
}

/// For tests only: it installs next to `dir`. Production callers must use
/// `install_into` with the coordinator's root so packages land in the profile store.
pub fn install(dir: &Path, profile: Uuid) -> Result<PackageManifest> {
    let root = dir
        .parent()
        .context("package directory has no parent to hold the profile directory")?;
    install_into(root, dir, profile)
}

pub fn install_into(root: &Path, dir: &Path, profile: Uuid) -> Result<PackageManifest> {
    ensure!(!profile.is_nil(), "profile is required");
    ensure!(
        !fs::symlink_metadata(dir)
            .context("package directory is unreadable")?
            .is_symlink(),
        "package directory must not be a symlink"
    );
    let entries = scan(dir, LIMITS)?;
    let (manifest, files, declarations) = read_manifest(dir, &entries)?;
    let digest = digest(dir, &entries, LIMITS)?;
    let profile_dir = profile_directory(root, profile);
    create_private(&profile_dir)?;
    let core = crate::worker::runtime_catalog()?;
    let (existing, _) = records(root, profile)?;
    for node in &manifest.nodes {
        ensure!(
            !node.kind.starts_with("n8n-nodes-base.")
                && core
                    .node_schemas()
                    .all(|schema| schema.node_type != node.kind),
            "node kind {} collides with a built-in node type",
            node.kind
        );
        ensure!(
            existing
                .iter()
                .all(|(_, record)| record.name == manifest.name
                    || record.nodes.iter().all(|claimed| claimed.kind != node.kind)),
            "node kind {} is already provided by another package",
            node.kind
        );
    }
    // The digest is part of the directory name, so a reinstall never overwrites in place:
    // the old record stays resolvable until the new one is fully installed.
    let target = profile_dir.join(format!(
        "{}-{}",
        directory_name(&manifest.name, &manifest.version)?,
        &digest[..12]
    ));
    let stage = profile_dir.join(format!(".staging-{}", Uuid::new_v4()));
    create_private(&stage)?;
    let installed = stage_package(dir, &stage, &entries, &digest);
    let result = installed.and_then(|()| {
        let record = Record {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            api_version: manifest.api_version,
            digest: digest.clone(),
            source: dir.canonicalize()?.to_string_lossy().into_owned(),
            nodes: manifest
                .nodes
                .iter()
                .zip(files)
                .map(|(node, file)| RecordNode {
                    name: node.name.clone(),
                    kind: node.kind.clone(),
                    file,
                })
                .collect(),
            credentials: declarations,
        };
        let path = stage.join(RECORD);
        fs::write(&path, serde_json::to_vec(&record)?)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
        if target.exists() {
            remove_tree(&stage)?;
        } else {
            fs::rename(&stage, &target)?;
        }
        Ok(())
    });
    if let Err(error) = result {
        if let Err(cleanup) = remove_tree(&stage) {
            eprintln!("Community staging cleanup failed: {cleanup}");
        }
        return Err(error);
    }
    for (path, record) in existing {
        if record.name == manifest.name && path != target {
            if let Err(error) = remove_tree(&path) {
                eprintln!("Superseded community package could not be removed: {error}");
            }
        }
    }
    Ok(manifest)
}

pub fn resolve(root: &Path, profile: Uuid, node_type: &str) -> Result<InstalledNode> {
    ensure!(!profile.is_nil(), "profile is required");
    let (all, _) = records(root, profile)?;
    let mut matches: Vec<_> = all
        .into_iter()
        .filter(|(_, record)| record.nodes.iter().any(|node| node.kind == node_type))
        .collect();
    ensure!(
        matches
            .windows(2)
            .all(|pair| pair[0].1.name == pair[1].1.name),
        "node kind {node_type} is claimed by several packages"
    );
    // Only an interrupted cleanup leaves two versions of one package; take the newest record.
    matches.sort_by_key(|(directory, _)| {
        (
            fs::metadata(directory.join(RECORD))
                .and_then(|metadata| metadata.modified())
                .ok(),
            directory.clone(),
        )
    });
    if let Some((directory, record)) = matches.pop() {
        let node = record
            .nodes
            .iter()
            .find(|node| node.kind == node_type)
            .context("package record is invalid")?;
        let installed = installed_node(&directory, &record, node)?;
        verify(&installed)?;
        let source = Path::new(&record.source);
        // A source that still exists but differs means the installed copy is stale.
        if source.exists() {
            let entries = scan(source, LIMITS)?;
            ensure!(
                digest(source, &entries, LIMITS)? == record.digest,
                "package source changed since installation; reinstall {}",
                record.name
            );
        }
        return Ok(installed);
    }
    bail!("community node {node_type} is not installed for this profile")
}

/// Re-hashes the installed copy. Called immediately before every sandbox launch.
pub fn verify(installed: &InstalledNode) -> Result<()> {
    let entries = scan(&installed.root, LIMITS)?;
    ensure!(
        digest(&installed.root, &entries, LIMITS)? == installed.digest,
        "installed package {} no longer matches its digest",
        installed.package
    );
    Ok(())
}

/// Removes an installed package. Workflows that use its nodes keep their data and
/// become unresolved.
pub fn remove(root: &Path, profile: Uuid, package: &str) -> Result<()> {
    for (directory, record) in records(root, profile)?.0 {
        if record.name == package {
            return remove_tree(&directory);
        }
    }
    bail!("package {package} is not installed for this profile")
}

/// Registers every installed node of the profile so Task 6 version resolution accepts it.
/// A record or node that cannot be registered is skipped and reported, never fatal.
pub fn register(catalog: &mut Catalog, root: &Path, profile: Uuid) -> Result<Vec<String>> {
    let (installed, mut skipped) = records(root, profile)?;
    for (_, record) in installed {
        for node in &record.nodes {
            let registered = catalog.register_node(NodeSchema {
                node_type: node.kind.clone(),
                versions: 1..=u32::MAX,
                ports: n8n_ports(&node.kind, 1),
                credentials: record
                    .credentials
                    .iter()
                    .map(|credential| credential.name.clone())
                    .collect(),
                error_output: true,
                variable_ports: true,
            });
            if let Err(error) = registered {
                skipped.push(format!("{}: {error}", node.kind));
            }
        }
    }
    Ok(skipped)
}

fn profile_directory(root: &Path, profile: Uuid) -> PathBuf {
    root.join(COMMUNITY_DIR).join(profile.to_string())
}

fn create_private(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    Ok(())
}

fn read_record(directory: &Path) -> Result<Record> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(directory.join(RECORD))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECORD_BYTES,
        "package record is too large"
    );
    let record: Record = serde_json::from_slice(&bytes).context("package record is invalid")?;
    let expected = format!(
        "{}-{}",
        directory_name(&record.name, &record.version)?,
        record
            .digest
            .get(..12)
            .context("package digest is invalid")?
    );
    ensure!(
        directory.file_name().and_then(|name| name.to_str()) == Some(expected.as_str()),
        "package record does not match its directory"
    );
    Ok(record)
}

/// Valid records plus a description of every directory that was skipped.
fn records(root: &Path, profile: Uuid) -> Result<(Vec<(PathBuf, Record)>, Vec<String>)> {
    let profile_dir = profile_directory(root, profile);
    let Ok(listing) = fs::read_dir(&profile_dir) else {
        return Ok((Vec::new(), Vec::new()));
    };
    let (mut records, mut skipped) = (Vec::new(), Vec::new());
    for entry in listing {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        match read_record(&entry.path()) {
            Ok(record) => records.push((entry.path(), record)),
            Err(error) => skipped.push(format!("{}: {error}", entry.file_name().to_string_lossy())),
        }
    }
    Ok((records, skipped))
}

fn installed_node(directory: &Path, record: &Record, node: &RecordNode) -> Result<InstalledNode> {
    ensure!(
        record.api_version == API_VERSION && safe_relative(&node.file).is_some(),
        "package record is invalid"
    );
    Ok(InstalledNode {
        kind: node.kind.clone(),
        package: record.name.clone(),
        version: record.version.clone(),
        entry: node.file.clone(),
        root: directory.join(PACKAGE),
        digest: record.digest.clone(),
        credentials: record
            .credentials
            .iter()
            .map(credential_type)
            .collect::<Result<_>>()?,
    })
}

fn read_manifest(
    dir: &Path,
    entries: &[FileEntry],
) -> Result<(PackageManifest, Vec<String>, Vec<CredentialDeclaration>)> {
    ensure!(
        entries
            .iter()
            .any(|entry| entry.relative == Path::new("package.json")),
        "package.json is missing"
    );
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(dir.join("package.json"))?)
        .context("package.json is not valid JSON")?;
    let name = manifest["name"]
        .as_str()
        .context("package.json has no name")?;
    let version = manifest["version"]
        .as_str()
        .context("package.json has no version")?;
    directory_name(name, version)?;
    let n8n = manifest
        .get("n8n")
        .and_then(|value| value.as_object())
        .context("package.json has no n8n section")?;
    let api_version = n8n
        .get("n8nNodesApiVersion")
        .and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok())
        .context("package.json has no n8nNodesApiVersion")?;
    ensure!(
        api_version == API_VERSION,
        "n8nNodesApiVersion {api_version} is not supported"
    );
    let mut nodes = Vec::new();
    let mut files = Vec::new();
    for value in n8n
        .get("nodes")
        .and_then(|value| value.as_array())
        .context("n8n.nodes must be a list")?
    {
        let file = value.as_str().context("n8n.nodes entries must be paths")?;
        let relative = safe_relative(file).context("node path must stay inside the package")?;
        ensure!(
            entries.iter().any(|entry| entry.relative == relative),
            "node file {file} is not in the package"
        );
        let stem = relative
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.strip_suffix(".node").unwrap_or(stem))
            .context("node file name is invalid")?;
        ensure!(
            !stem.is_empty()
                && stem
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric()),
            "node file name {file} is not a valid node name"
        );
        let mut characters = stem.chars();
        let first = characters
            .next()
            .map(|character| character.to_ascii_lowercase())
            .context("node name is empty")?;
        let kind = format!("{name}.{first}{}", characters.as_str());
        ensure!(
            nodes.iter().all(|node: &PackageNode| node.kind != kind),
            "node {kind} is declared twice"
        );
        nodes.push(PackageNode {
            name: stem.to_owned(),
            kind,
        });
        files.push(file.to_owned());
    }
    let declarations: Vec<CredentialDeclaration> = n8n
        .get("credentials")
        .and_then(|value| value.as_array())
        .context("n8n.credentials must be a list")?
        .iter()
        .map(|value| {
            ensure!(
                value.is_object(),
                "credential classes are JavaScript and are not evaluated on the host; declare the credential as {{\"name\",\"inject\":{{\"type\",\"name\"}}}}"
            );
            serde_json::from_value(value.clone()).context("credential declaration is invalid")
        })
        .collect::<Result<_>>()?;
    let credentials = declarations
        .iter()
        .map(credential_type)
        .collect::<Result<Vec<_>>>()?;
    Ok((
        PackageManifest {
            name: name.to_owned(),
            version: version.to_owned(),
            api_version,
            nodes,
            credentials,
        },
        files,
        declarations,
    ))
}

fn credential_type(declaration: &CredentialDeclaration) -> Result<CredentialType> {
    ensure!(
        !declaration.name.is_empty()
            && declaration.name.len() <= 64
            && declaration
                .name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_.-".contains(character)),
        "credential name {:?} is invalid",
        declaration.name
    );
    let header_name = || {
        let name = declaration
            .inject
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .context("this injection kind needs a name")?;
        Ok::<_, anyhow::Error>(name)
    };
    let field = |name: &str, kind| CredentialField {
        name: name.into(),
        kind,
        required: true,
    };
    let (inject, fields) = match declaration.inject.kind.as_str() {
        "header" => (
            Injection::Header(header_name()?),
            vec![field("value", CredentialFieldKind::Secret)],
        ),
        "query" => (
            Injection::Query(header_name()?),
            vec![field("value", CredentialFieldKind::Secret)],
        ),
        "bearer" => (
            Injection::Bearer,
            vec![field("token", CredentialFieldKind::Secret)],
        ),
        "basic" => (
            Injection::Basic,
            vec![
                field("username", CredentialFieldKind::Text),
                field("password", CredentialFieldKind::Secret),
            ],
        ),
        other => bail!(
            "credential {} uses injection {other}, which the broker cannot apply; only header, bearer, basic and query are supported",
            declaration.name
        ),
    };
    Ok(CredentialType {
        name: declaration.name.clone(),
        fields,
        inject,
    })
}

fn directory_name(name: &str, version: &str) -> Result<String> {
    let segment = |segment: &str| {
        !segment.is_empty()
            && segment.len() <= 214
            && segment
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && segment.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || "._-".contains(character)
            })
    };
    let valid_name = match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, package)| segment(scope) && segment(package)),
        None => segment(name),
    };
    ensure!(valid_name, "package name {name:?} is not a valid npm name");
    ensure!(
        !version.is_empty()
            && version.len() <= 64
            && version
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
            && version
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || ".+-".contains(character)),
        "package version {version:?} is invalid"
    );
    Ok(format!("{}@{version}", name.replace('/', "__")))
}

fn safe_relative(path: &str) -> Option<PathBuf> {
    let candidate = Path::new(path);
    let mut clean = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn scan(dir: &Path, limits: Limits) -> Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let mut total = 0u64;
    let mut pending = vec![(dir.to_path_buf(), PathBuf::new(), 0usize)];
    while let Some((path, relative, depth)) = pending.pop() {
        ensure!(depth <= limits.depth, "package tree is too deep");
        for entry in
            fs::read_dir(&path).with_context(|| format!("cannot read {}", path.display()))?
        {
            let entry = entry?;
            let name = entry.file_name();
            ensure!(name.to_str().is_some(), "package contains a non-UTF-8 name");
            let child_relative = relative.join(&name);
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                bail!("package contains a symlink: {}", child_relative.display());
            } else if kind.is_dir() {
                pending.push((entry.path(), child_relative, depth + 1));
            } else if kind.is_file() {
                let size = entry.metadata()?.len();
                ensure!(
                    size <= limits.file_bytes,
                    "package file {} is too large",
                    child_relative.display()
                );
                total += size;
                ensure!(total <= limits.total_bytes, "package is too large");
                entries.push(FileEntry {
                    relative: child_relative,
                    size,
                });
                ensure!(entries.len() <= limits.files, "package has too many files");
            } else {
                bail!(
                    "package contains a special file: {}",
                    child_relative.display()
                );
            }
        }
    }
    entries.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(entries)
}

fn open_regular(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "package contains a special file"
    );
    Ok(file)
}

fn digest(dir: &Path, entries: &[FileEntry], limits: Limits) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    for entry in entries {
        let relative = entry
            .relative
            .to_str()
            .context("package contains a non-UTF-8 name")?;
        hasher.update((relative.len() as u64).to_le_bytes());
        hasher.update(relative.as_bytes());
        hasher.update(entry.size.to_le_bytes());
        let mut file = open_regular(&dir.join(&entry.relative))?.take(limits.file_bytes + 1);
        let mut buffer = [0u8; 64 * 1024];
        let mut read_bytes = 0u64;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            read_bytes += count as u64;
            hasher.update(&buffer[..count]);
        }
        total += read_bytes;
        ensure!(
            read_bytes == entry.size && total <= limits.total_bytes,
            "package changed while it was being read"
        );
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn stage_package(
    source: &Path,
    stage: &Path,
    entries: &[FileEntry],
    digest_value: &str,
) -> Result<()> {
    let package = stage.join(PACKAGE);
    create_private(&package)?;
    for entry in entries {
        let destination = package.join(&entry.relative);
        if let Some(parent) = destination.parent() {
            create_private(parent)?;
        }
        let mut input = open_regular(&source.join(&entry.relative))?.take(LIMITS.file_bytes + 1);
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&destination)?;
        std::io::copy(&mut input, &mut output)?;
    }
    let copied = scan(&package, LIMITS)?;
    ensure!(
        digest(&package, &copied, LIMITS)? == digest_value,
        "package changed while it was being installed"
    );
    harden(&package)?;
    Ok(())
}

// Directories are read-only but traversable (0o555) because the sandbox user is not
// the owner; the profile directories above stay 0o700.
fn harden(directory: &Path) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            harden(&entry.path())?;
        } else {
            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o444))?;
        }
    }
    fs::set_permissions(directory, fs::Permissions::from_mode(0o555))?;
    Ok(())
}

fn remove_tree(path: &Path) -> Result<()> {
    fn unlock(path: &Path) -> Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            for entry in fs::read_dir(path)? {
                unlock(&entry?.path())?;
            }
        }
        Ok(())
    }
    if fs::symlink_metadata(path).is_ok() {
        unlock(path)?;
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::os::unix::fs::PermissionsExt;
    use uuid::Uuid;

    #[test]
    fn community_install_rejects_traversal_and_records_digest() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let profile = Uuid::new_v4();
        let package = root.path().join("pkg");
        std::fs::create_dir_all(package.join("dist"))?;
        std::fs::write(package.join("package.json"), br#"{"name":"n8n-nodes-fixture","version":"1.0.0","n8n":{"n8nNodesApiVersion":1,"nodes":["dist/Fixture.node.js"],"credentials":[]}}"#)?;
        std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
        let manifest = install(&package, profile)?;
        assert_eq!(manifest.nodes.len(), 1);
        let resolved = resolve(root.path(), profile, &manifest.nodes[0].kind)?;
        assert_eq!(resolved.digest.len(), 64);
        std::fs::write(
            package.join("dist/Fixture.node.js"),
            "module.exports = {changed:true}",
        )?;
        assert!(resolve(root.path(), profile, &manifest.nodes[0].kind).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", package.join("dist/leak.js"))?;
            assert!(install(&package, profile).is_err());
        }
        Ok(())
    }

    fn fixture(root: &Path, package_json: &str) -> Result<PathBuf> {
        let package = root.join("pkg");
        std::fs::create_dir_all(package.join("dist"))?;
        std::fs::write(package.join("package.json"), package_json)?;
        std::fs::write(package.join("dist/Fixture.node.js"), "module.exports = {}")?;
        Ok(package)
    }

    fn manifest_json(name: &str, nodes: &str, credentials: &str, api: u32) -> String {
        format!(
            r#"{{"name":"{name}","version":"1.0.0","n8n":{{"n8nNodesApiVersion":{api},"nodes":{nodes},"credentials":{credentials}}}}}"#
        )
    }

    #[test]
    fn install_rejects_hostile_manifests() -> Result<()> {
        let profile = Uuid::new_v4();
        for (name, nodes, credentials, api) in [
            ("n8n-nodes-x", r#"["../outside.js"]"#, "[]", 1),
            ("n8n-nodes-x", r#"["/etc/passwd"]"#, "[]", 1),
            ("n8n-nodes-x", r#"["dist/Missing.node.js"]"#, "[]", 1),
            ("n8n-nodes-x", r#"["dist/Fixture.node.js"]"#, "[]", 2),
            ("../x", r#"["dist/Fixture.node.js"]"#, "[]", 1),
            ("@scope/..", r#"["dist/Fixture.node.js"]"#, "[]", 1),
            (
                "n8n-nodes-x",
                r#"["dist/Fixture.node.js"]"#,
                r#"["dist/C.credentials.js"]"#,
                1,
            ),
            (
                "n8n-nodes-x",
                r#"["dist/Fixture.node.js"]"#,
                r#"[{"name":"oauth","inject":{"type":"oauth2"}}]"#,
                1,
            ),
        ] {
            let root = tempfile::tempdir()?;
            let _cleanup = Cleanup(root.path().to_path_buf());
            let package = fixture(root.path(), &manifest_json(name, nodes, credentials, api))?;
            assert!(
                install(&package, profile).is_err(),
                "{name} {nodes} {credentials} {api}"
            );
        }
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let package = fixture(root.path(), "{}")?;
        std::fs::remove_file(package.join("package.json"))?;
        assert!(install(&package, profile).is_err());
        Ok(())
    }

    #[test]
    fn package_does_not_resolve_for_another_profile_or_after_tampering() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let owner = Uuid::new_v4();
        let package = fixture(
            root.path(),
            &manifest_json(
                "n8n-nodes-fixture",
                r#"["dist/Fixture.node.js"]"#,
                r#"[{"name":"fixtureApi","inject":{"type":"header","name":"X-Key"}}]"#,
                1,
            ),
        )?;
        let manifest = install(&package, owner)?;
        let kind = &manifest.nodes[0].kind;
        assert_eq!(kind, "n8n-nodes-fixture.fixture");
        assert_eq!(
            manifest.credentials[0].inject,
            Injection::Header("X-Key".into())
        );
        assert!(resolve(root.path(), Uuid::new_v4(), kind).is_err());
        let resolved = resolve(root.path(), owner, kind)?;
        assert_eq!(
            std::fs::metadata(resolved.root.join("dist/Fixture.node.js"))?
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        let mut catalog = Catalog::default();
        register(&mut catalog, root.path(), owner)?;
        assert!(catalog.resolve_version(kind, 3.0).is_some());
        let mut other = Catalog::default();
        register(&mut other, root.path(), Uuid::new_v4())?;
        assert!(other.resolve_version(kind, 1.0).is_none());

        // Tampering with the installed copy (source untouched) is caught by verify.
        let file = resolved.root.join("dist/Fixture.node.js");
        std::fs::set_permissions(
            resolved.root.join("dist"),
            std::fs::Permissions::from_mode(0o755),
        )?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
        std::fs::write(&file, "module.exports = {evil:true}")?;
        assert!(verify(&resolved).is_err());
        assert!(resolve(root.path(), owner, kind).is_err());

        remove(root.path(), owner, "n8n-nodes-fixture")?;
        assert!(resolve(root.path(), owner, kind).is_err());
        Ok(())
    }

    #[test]
    fn install_bounds_the_file_count() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let package = fixture(
            root.path(),
            &manifest_json("n8n-nodes-x", r#"["dist/Fixture.node.js"]"#, "[]", 1),
        )?;
        for index in 0..5 {
            std::fs::write(package.join(format!("extra{index}")), "x")?;
        }
        let limits = Limits { files: 4, ..LIMITS };
        assert!(scan(&package, limits).is_err());
        assert!(scan(&package, Limits { depth: 0, ..LIMITS }).is_err());
        assert!(
            scan(
                &package,
                Limits {
                    total_bytes: 10,
                    ..LIMITS
                }
            )
            .is_err()
        );
        assert!(scan(&package, LIMITS).is_ok());
        Ok(())
    }

    fn write_package(
        root: &Path,
        directory: &str,
        name: &str,
        version: &str,
        credentials: &str,
        file: &str,
    ) -> Result<PathBuf> {
        let package = root.join(directory);
        std::fs::create_dir_all(package.join("dist"))?;
        std::fs::write(
            package.join("package.json"),
            format!(
                r#"{{"name":"{name}","version":"{version}","n8n":{{"n8nNodesApiVersion":1,"nodes":["dist/{file}"],"credentials":{credentials}}}}}"#
            ),
        )?;
        std::fs::write(
            package.join("dist").join(file),
            format!("module.exports = {{v:\"{version}\"}}"),
        )?;
        Ok(package)
    }

    fn profile_entries(root: &Path, profile: Uuid) -> Result<Vec<String>> {
        let mut names: Vec<String> = std::fs::read_dir(profile_directory(root, profile))?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<_>>()?;
        names.sort();
        Ok(names)
    }

    #[test]
    fn install_rejects_kinds_that_collide_with_built_in_or_other_packages() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let profile = Uuid::new_v4();
        for (name, file) in [
            ("n8n-nodes-base", "Code.node.js"),
            ("n8n-nodes-base", "Anything.node.js"),
        ] {
            let package = write_package(root.path(), "core", name, "1.0.0", "[]", file)?;
            let error = install_into(root.path(), &package, profile).expect_err("collision");
            assert!(error.to_string().contains("built-in"), "{error}");
            std::fs::remove_dir_all(&package)?;
        }
        let other = write_package(
            root.path(),
            "other",
            "n8n-nodes-other",
            "1.0.0",
            "[]",
            "Fixture.node.js",
        )?;
        install_into(root.path(), &other, profile)?;
        let record_path = profile_directory(root.path(), profile)
            .join(profile_entries(root.path(), profile)?.remove(0))
            .join(RECORD);
        std::fs::set_permissions(&record_path, std::fs::Permissions::from_mode(0o644))?;
        let text = std::fs::read_to_string(&record_path)?
            .replace("n8n-nodes-other.fixture", "n8n-nodes-fixture.fixture");
        std::fs::write(&record_path, text)?;
        let package = write_package(
            root.path(),
            "fixture",
            "n8n-nodes-fixture",
            "1.0.0",
            "[]",
            "Fixture.node.js",
        )?;
        let error = install_into(root.path(), &package, profile).expect_err("claimed");
        assert!(error.to_string().contains("another package"), "{error}");
        Ok(())
    }

    #[test]
    fn reinstall_replaces_only_after_success_and_keeps_one_record() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let profile = Uuid::new_v4();
        let first = write_package(
            root.path(),
            "v1",
            "n8n-nodes-fixture",
            "1.0.0",
            "[]",
            "Fixture.node.js",
        )?;
        install_into(root.path(), &first, profile)?;
        let kind = "n8n-nodes-fixture.fixture";
        assert_eq!(resolve(root.path(), profile, kind)?.version, "1.0.0");

        let broken = write_package(
            root.path(),
            "broken",
            "n8n-nodes-fixture",
            "2.0.0",
            r#"[{"name":"api","inject":{"type":"oauth2"}}]"#,
            "Fixture.node.js",
        )?;
        assert!(install_into(root.path(), &broken, profile).is_err());
        assert_eq!(resolve(root.path(), profile, kind)?.version, "1.0.0");
        assert_eq!(profile_entries(root.path(), profile)?.len(), 1);

        let second = write_package(
            root.path(),
            "v2",
            "n8n-nodes-fixture",
            "2.0.0",
            "[]",
            "Fixture.node.js",
        )?;
        install_into(root.path(), &second, profile)?;
        assert_eq!(resolve(root.path(), profile, kind)?.version, "2.0.0");
        assert_eq!(profile_entries(root.path(), profile)?.len(), 1);
        let mut catalog = Catalog::default();
        assert!(register(&mut catalog, root.path(), profile)?.is_empty());
        // Reinstalling identical content is a no-op, not an error.
        install_into(root.path(), &second, profile)?;
        assert_eq!(profile_entries(root.path(), profile)?.len(), 1);
        Ok(())
    }

    #[test]
    fn register_skips_a_bad_record_and_reports_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let _cleanup = Cleanup(root.path().to_path_buf());
        let profile = Uuid::new_v4();
        let package = write_package(
            root.path(),
            "pkg",
            "n8n-nodes-fixture",
            "1.0.0",
            "[]",
            "Fixture.node.js",
        )?;
        install_into(root.path(), &package, profile)?;
        let bogus = profile_directory(root.path(), profile).join("bogus-0123456789ab");
        std::fs::create_dir(&bogus)?;
        std::fs::write(bogus.join(RECORD), "not json")?;
        let mut catalog = Catalog::default();
        let skipped = register(&mut catalog, root.path(), profile)?;
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].starts_with("bogus-"));
        assert!(
            catalog
                .resolve_version("n8n-nodes-fixture.fixture", 1.0)
                .is_some()
        );
        assert!(resolve(root.path(), profile, "n8n-nodes-fixture.fixture").is_ok());
        Ok(())
    }
}
