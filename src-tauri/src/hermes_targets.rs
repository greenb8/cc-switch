//! Hermes write targets.
//!
//! CC Switch manages one Hermes home ([`hermes_config::get_hermes_dir`], the *primary*
//! target). A provider can also be written to other Hermes homes: the profiles found next
//! to the primary one, and folders the user added by hand. Which provider goes where is
//! kept in `settings.json`, because folder paths only mean something on this machine.
//!
//! A target is identified by its folder path. A name such as `alpha` would quietly start
//! meaning another folder once the Hermes directory is changed in Settings.
//!
//! Extra targets only ever get their `custom_providers` list changed. The default model,
//! MCP, Skills and memory stay with the primary home.

use crate::app_config::AppType;
use crate::error::AppError;
use crate::hermes_config::{self, HermesHome, ProviderEntryState};
use crate::provider::Provider;
use crate::services::provider::{ProviderMutationResult, ProviderService};
use crate::store::AppState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// A Hermes home the user added by hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HermesCustomTarget {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HermesTargetKind {
    Primary,
    Profile,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HermesTargetStatus {
    NotAdded,
    Added,
    Differs,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HermesTarget {
    pub path: String,
    pub name: String,
    pub kind: HermesTargetKind,
    /// Ticked for the provider asked about. Always false for the primary target, whose
    /// state is whether the provider is in its config.
    pub selected: bool,
    pub status: HermesTargetStatus,
}

/// A target that could not be written, named the way the picker names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HermesTargetFailure {
    pub name: String,
    pub error: String,
}

/// A saved provider, plus the extra targets it could not be written to.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProvider {
    #[serde(flatten)]
    pub result: ProviderMutationResult,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hermes_target_failures: Vec<HermesTargetFailure>,
}

impl From<ProviderMutationResult> for SavedProvider {
    fn from(result: ProviderMutationResult) -> Self {
        Self {
            result,
            hermes_target_failures: Vec::new(),
        }
    }
}

/// Files that make a folder a Hermes profile (Hermes `_PROFILE_IDENTITY_MARKERS`).
const IDENTITY_FILES: [&str; 6] = [
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];
/// Files that make a folder a Hermes home (Hermes `_HERMES_HOME_MARKERS`).
const HOME_FILES: [&str; 3] = ["config.yaml", ".env", "state.db"];

/// Held while ticks are changed or followed, so an edit cannot write a provider back into
/// a target that is being unticked.
fn ticks_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

// ============================================================================
// Detection
// ============================================================================

fn has_any(dir: &Path, files: &[&str]) -> bool {
    // Hermes counts dangling symlinks too.
    files.iter().any(|file| {
        let path = dir.join(file);
        path.is_file() || path.is_symlink()
    })
}

/// Hermes `^[a-z0-9][a-z0-9_-]{0,63}$`.
fn is_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let plain = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&bytes.len())
        && plain(&bytes[0])
        && bytes.iter().all(|b| plain(b) || matches!(b, b'_' | b'-'))
}

/// `profile delete` may leave the folder behind and mark it in `profiles/.deleted`.
fn is_marked_deleted(dir: &Path) -> bool {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return false;
    };
    if parent.file_name().is_none_or(|n| n != "profiles") {
        return false;
    }
    let marker = parent.join(".deleted").join(name);
    marker.exists() || marker.is_symlink()
}

fn is_live_home(dir: &Path) -> bool {
    dir.is_dir() && has_any(dir, &IDENTITY_FILES) && !is_marked_deleted(dir)
}

/// Resolved only to compare: the path the user knows is what gets shown and written.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The Hermes root `primary` belongs to: its grandparent when it is `<root>/profiles/<name>`.
fn hermes_root(primary: &Path) -> PathBuf {
    let named = primary
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_profile_name);
    let profiles = primary
        .parent()
        .filter(|p| named && p.file_name().is_some_and(|n| n == "profiles"));
    match profiles.and_then(|p| p.parent().map(|root| (p, root))) {
        Some((profiles, root))
            if root.file_name().is_some_and(|n| n == ".hermes")
                || has_any(root, &HOME_FILES)
                || profiles.join(".deleted").is_dir() =>
        {
            root.to_path_buf()
        }
        _ => primary.to_path_buf(),
    }
}

struct Home {
    name: String,
    path: PathBuf,
    kind: HermesTargetKind,
}

/// Every home a provider can be written to, the primary one first.
fn known_homes() -> Vec<Home> {
    let primary = hermes_config::get_hermes_dir();
    let root = hermes_root(&primary);
    let mut found = vec![("default".to_string(), root.clone())];
    let mut profiles: Vec<(String, PathBuf)> = std::fs::read_dir(root.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            is_profile_name(&name).then(|| (name, entry.path()))
        })
        .collect();
    profiles.sort();
    found.extend(profiles);

    let primary_name = found
        .iter()
        .find(|(_, path)| *path == primary)
        .map_or("default", |(name, _)| name)
        .to_string();
    let mut homes = vec![Home {
        name: primary_name,
        path: primary,
        kind: HermesTargetKind::Primary,
    }];
    let mut push = |name: String, path: PathBuf, kind| {
        if !homes.iter().any(|home| same_folder(&home.path, &path)) {
            homes.push(Home { name, path, kind });
        }
    };
    for (name, path) in found {
        if is_live_home(&path) {
            push(name, path, HermesTargetKind::Profile);
        }
    }
    for custom in crate::settings::hermes_custom_targets() {
        push(
            custom.name,
            PathBuf::from(custom.path),
            HermesTargetKind::Custom,
        );
    }
    homes
}

/// The name shown for a ticked folder, which may be gone by now.
fn name_of(homes: &[Home], path: &Path) -> String {
    if let Some(home) = homes.iter().find(|home| home.path == path) {
        return home.name.clone();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| path.display().to_string(), str::to_string)
}

/// `homes` plus the ticked folders that are no longer among them.
fn with_ticked(mut homes: Vec<Home>, ticked: &[String]) -> Vec<Home> {
    for path in ticked.iter().map(PathBuf::from) {
        if !homes.iter().any(|home| same_folder(&home.path, &path)) {
            homes.push(Home {
                name: name_of(&homes, &path),
                path,
                kind: HermesTargetKind::Profile,
            });
        }
    }
    homes
}

/// The targets `provider` can be written to, with what each one holds now.
pub fn list_targets(provider: Option<&Provider>) -> Vec<HermesTarget> {
    let ticked = provider
        .map(|p| crate::settings::hermes_provider_targets(&p.id))
        .unwrap_or_default();
    with_ticked(known_homes(), &ticked)
        .into_iter()
        .map(|home| {
            let primary = home.kind == HermesTargetKind::Primary;
            HermesTarget {
                status: status_of(&home, provider),
                selected: !primary
                    && ticked
                        .iter()
                        .any(|path| same_folder(Path::new(path), &home.path)),
                path: home.path.display().to_string(),
                name: home.name,
                kind: home.kind,
            }
        })
        .collect()
}

/// Names of the extra targets of every provider that has some, for the provider cards.
pub fn provider_target_names() -> BTreeMap<String, Vec<String>> {
    let homes = known_homes();
    crate::settings::get_settings()
        .hermes_provider_targets
        .into_iter()
        .map(|(id, paths)| {
            let names = paths
                .iter()
                .map(Path::new)
                .filter(|path| !same_folder(path, &homes[0].path))
                .map(|path| name_of(&homes, path))
                .collect();
            (id, names)
        })
        .collect()
}

fn status_of(home: &Home, provider: Option<&Provider>) -> HermesTargetStatus {
    // The primary home may not exist yet; CC Switch creates it.
    if home.kind != HermesTargetKind::Primary && !is_live_home(&home.path) {
        return HermesTargetStatus::Unavailable;
    }
    let state = match provider {
        Some(p) => hermes_config::provider_entry_state(&home.path, &p.id, &p.settings_config),
        None => {
            hermes_config::read_hermes_config_in(&home.path).map(|_| ProviderEntryState::Missing)
        }
    };
    match state {
        Ok(ProviderEntryState::Missing) => HermesTargetStatus::NotAdded,
        Ok(ProviderEntryState::Current) => HermesTargetStatus::Added,
        Ok(ProviderEntryState::Differs) => HermesTargetStatus::Differs,
        Err(error) => {
            log::warn!(
                "Hermes target {} is unreadable: {error}",
                home.path.display()
            );
            HermesTargetStatus::Unavailable
        }
    }
}

// ============================================================================
// Custom targets
// ============================================================================

pub fn add_custom_target(name: &str, path: &str) -> Result<(), AppError> {
    let _guard = crate::sync_utils::lock_file_operation(ticks_lock());
    let name = name.trim();
    // Rebuilt from its components, so a trailing slash does not make another target.
    let path: PathBuf = crate::settings::resolve_override_path(path.trim())
        .components()
        .collect();
    let shown = path.display();
    if name.is_empty() {
        return Err(AppError::localized(
            "hermes.target.nameRequired",
            "请填写目标名称",
            "Enter a name for this target",
        ));
    }
    if !path.is_absolute() {
        return Err(AppError::localized(
            "hermes.target.notAbsolute",
            format!("请填写绝对路径：{shown}"),
            format!("Enter an absolute path: {shown}"),
        ));
    }
    if !path.is_dir() {
        return Err(AppError::localized(
            "hermes.target.missing",
            format!("文件夹不存在：{shown}"),
            format!("This folder does not exist: {shown}"),
        ));
    }
    // API keys are written here, so an arbitrary folder is refused.
    if !has_any(&path, &HOME_FILES) || is_marked_deleted(&path) {
        return Err(AppError::localized(
            "hermes.target.notHermes",
            format!("不是 Hermes 目录（没有 config.yaml、.env 或 state.db）：{shown}"),
            format!("This is not a Hermes folder (no config.yaml, .env or state.db): {shown}"),
        ));
    }
    for home in known_homes() {
        if same_folder(&home.path, &path) {
            return Err(AppError::localized(
                "hermes.target.duplicate",
                format!("这个文件夹已经在列表里，名称是「{}」", home.name),
                format!("This folder is already listed as \"{}\"", home.name),
            ));
        }
        if home.name == name {
            return Err(AppError::localized(
                "hermes.target.nameTaken",
                format!("已有名称为「{name}」的目标"),
                format!("Another target already has the name \"{name}\""),
            ));
        }
    }
    let target = HermesCustomTarget {
        name: name.to_string(),
        path: path.display().to_string(),
    };
    crate::settings::update_hermes_targets(|custom, _| custom.push(target))
}

/// Forget a custom target and the ticks on it. Its config is left as it is.
pub fn remove_custom_target(path: &str) -> Result<(), AppError> {
    let _guard = crate::sync_utils::lock_file_operation(ticks_lock());
    crate::settings::update_hermes_targets(|custom, ticks| {
        custom.retain(|target| target.path != path);
        ticks.retain(|_, paths| {
            paths.retain(|ticked| ticked != path);
            !paths.is_empty()
        });
    })
}

// ============================================================================
// Writing providers
// ============================================================================

fn store_ticks(provider_id: &str, paths: Vec<String>) -> Result<(), AppError> {
    if crate::settings::hermes_provider_targets(provider_id) == paths {
        return Ok(());
    }
    crate::settings::update_hermes_targets(|_, ticks| {
        if paths.is_empty() {
            ticks.remove(provider_id);
        } else {
            ticks.insert(provider_id.to_string(), paths);
        }
    })
}

/// Whether `provider_id` is ticked for any extra target.
pub(crate) fn is_ticked(provider_id: &str) -> bool {
    !crate::settings::hermes_provider_targets(provider_id).is_empty()
}

/// Drop the ticks of `provider_id` without touching any config.
pub(crate) fn forget(provider_id: &str) -> Result<(), AppError> {
    let _guard = crate::sync_utils::lock_file_operation(ticks_lock());
    store_ticks(provider_id, Vec::new())
}

/// Bring the extra targets in line with the saved `provider`: `targets` replaces its ticks
/// (`None` keeps them), then every ticked target is written. One failure does not stop the
/// others.
///
/// Call it once the row is saved, so a refused save leaves every target as it was.
pub(crate) fn save_to_targets(
    provider: &Provider,
    targets: Option<Vec<String>>,
) -> Result<(), AppError> {
    let _guard = crate::sync_utils::lock_file_operation(ticks_lock());
    let mut failures = match targets {
        Some(targets) => target_failures(change_ticks(&provider.id, targets))?,
        None => Vec::new(),
    };
    let more = write_to_ticked(provider);
    // A target that could be neither cleaned nor written is reported once.
    failures.retain(|f| more.iter().all(|m| m.name != f.name));
    failures.extend(more);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::HermesTargets(failures))
    }
}

fn write_to_ticked(provider: &Provider) -> Vec<HermesTargetFailure> {
    let ticked = crate::settings::hermes_provider_targets(&provider.id);
    if ticked.is_empty() {
        return Vec::new();
    }
    let homes = known_homes();
    let primary = hermes_config::get_hermes_dir();
    let mut failures = Vec::new();
    for path in ticked.iter().map(PathBuf::from) {
        // The primary config follows its own "added" state.
        if same_folder(&path, &primary) {
            continue;
        }
        let written = if is_live_home(&path) {
            hermes_config::set_provider_in(
                &HermesHome::extra(path.clone()),
                &provider.id,
                provider.settings_config.clone(),
            )
            .map(|_| ())
        } else {
            Err(AppError::localized(
                "hermes.target.unavailable",
                format!("已不是可用的 Hermes 目录：{}", path.display()),
                format!("No longer a usable Hermes folder: {}", path.display()),
            ))
        };
        if let Err(error) = written {
            log::warn!(
                "Failed to write Hermes provider '{}' to {}: {error}",
                provider.id,
                path.display()
            );
            failures.push(HermesTargetFailure {
                name: name_of(&homes, &path),
                error: error.to_string(),
            });
        }
    }
    failures
}

/// Take `provider_id` out of every ticked target, before the provider is deleted.
pub(crate) fn remove_from_ticked(provider_id: &str) -> Result<(), AppError> {
    let _guard = crate::sync_utils::lock_file_operation(ticks_lock());
    change_ticks(provider_id, Vec::new())
}

/// Refuse to delete `provider_id` while a ticked target uses it as its default.
pub(crate) fn ensure_removable(provider_id: &str) -> Result<(), AppError> {
    let ticked = crate::settings::hermes_provider_targets(provider_id);
    ensure_not_default(&known_homes(), &dropped_targets(&ticked, &[]), provider_id)
}

/// `next` without repeats. Only listed targets and the ones already ticked are accepted.
fn listed_targets(
    homes: &[Home],
    previous: &[String],
    next: Vec<String>,
) -> Result<Vec<String>, AppError> {
    let mut ticks: Vec<String> = Vec::new();
    for path in next {
        let known = previous.contains(&path)
            || homes
                .iter()
                .any(|h| h.kind != HermesTargetKind::Primary && h.path == Path::new(&path));
        if !known {
            return Err(AppError::localized(
                "hermes.target.unknown",
                format!("不在 Hermes 目标列表里：{path}"),
                format!("Not one of the listed Hermes targets: {path}"),
            ));
        }
        if !ticks.contains(&path) {
            ticks.push(path);
        }
    }
    Ok(ticks)
}

/// Targets in `previous` but not in `next` that hold an entry to remove.
fn dropped_targets(previous: &[String], next: &[String]) -> Vec<PathBuf> {
    let primary = hermes_config::get_hermes_dir();
    previous
        .iter()
        .map(PathBuf::from)
        .filter(|path| {
            is_live_home(path)
                && !same_folder(path, &primary)
                && !next.iter().any(|kept| same_folder(Path::new(kept), path))
        })
        .collect()
}

fn ensure_not_default(
    homes: &[Home],
    dropped: &[PathBuf],
    provider_id: &str,
) -> Result<(), AppError> {
    let in_use: Vec<_> = dropped
        .iter()
        // An unreadable config is reported when removing the entry.
        .filter(|path| hermes_config::is_default_provider_in(path, provider_id).unwrap_or(false))
        .map(|path| name_of(homes, path))
        .collect();
    if in_use.is_empty() {
        return Ok(());
    }
    let names = in_use.join(", ");
    Err(AppError::localized(
        "hermes.target.inUse",
        format!("Hermes 目标 {names} 正把这个供应商用作默认供应商，请先在那里换成别的"),
        format!("This provider is the default in Hermes target {names}. Choose another default there first"),
    ))
}

/// Everything that can refuse `targets`, checked before the provider is saved.
/// `saved_id` is its id until now; `None` for a new provider.
fn check_targets(
    saved_id: Option<&str>,
    provider: &Provider,
    targets: &[String],
) -> Result<(), AppError> {
    let homes = known_homes();
    let previous = saved_id
        .map(crate::settings::hermes_provider_targets)
        .unwrap_or_default();
    let next = listed_targets(&homes, &previous, targets.to_vec())?;
    if let Some(id) = saved_id {
        ensure_not_default(&homes, &dropped_targets(&previous, &next), id)?;
        if id == provider.id {
            return Ok(());
        }
    }
    // Under a new key, an entry of that name is not ours: the form could not show it.
    let taken: Vec<_> = next
        .iter()
        .map(Path::new)
        .filter(|path| {
            hermes_config::provider_entry_state(path, &provider.id, &provider.settings_config)
                .is_ok_and(|state| state != ProviderEntryState::Missing)
        })
        .map(|path| name_of(&homes, path))
        .collect();
    if taken.is_empty() {
        return Ok(());
    }
    let (names, id) = (taken.join(", "), &provider.id);
    Err(AppError::localized(
        "hermes.target.keyTaken",
        format!("Hermes 目标 {names} 里已有名为「{id}」的供应商。请换一个供应商标识，或取消勾选该目标"),
        format!("Hermes target {names} already has a provider called \"{id}\". Use another provider key, or untick that target"),
    ))
}

/// Make `next` the ticked targets of `provider_id`, removing its entry from the ones no
/// longer ticked. A target whose entry could not be removed stays ticked.
///
/// Nothing changes when one of those targets still uses the provider as its default.
fn change_ticks(provider_id: &str, next: Vec<String>) -> Result<(), AppError> {
    let previous = crate::settings::hermes_provider_targets(provider_id);
    let homes = known_homes();
    let mut ticks = listed_targets(&homes, &previous, next)?;
    let dropped = dropped_targets(&previous, &ticks);
    ensure_not_default(&homes, &dropped, provider_id)?;

    let mut failures = Vec::new();
    for path in dropped {
        let removed =
            hermes_config::remove_provider_in(&HermesHome::extra(path.clone()), provider_id);
        if let Err(error) = removed {
            failures.push(HermesTargetFailure {
                name: name_of(&homes, &path),
                error: error.to_string(),
            });
            ticks.push(path.display().to_string());
        }
    }
    store_ticks(provider_id, ticks)?;
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::HermesTargets(failures))
    }
}

/// Split "saved, but some targets failed" from errors that stopped the save.
fn target_failures(written: Result<(), AppError>) -> Result<Vec<HermesTargetFailure>, AppError> {
    match written {
        Ok(()) => Ok(Vec::new()),
        Err(AppError::HermesTargets(failures)) => Ok(failures),
        Err(error) => Err(error),
    }
}

/// Add a provider and write it to `targets` as well.
pub fn add_provider(
    state: &AppState,
    provider: Provider,
    add_to_live: bool,
    targets: Option<Vec<String>>,
) -> Result<SavedProvider, AppError> {
    if let Some(targets) = &targets {
        check_targets(None, &provider, targets)?;
    }
    let result =
        ProviderService::add_with_outcome(state, AppType::Hermes, provider.clone(), add_to_live)?;
    let hermes_target_failures = match targets {
        Some(targets) => target_failures(save_to_targets(&provider, Some(targets)))?,
        None => Vec::new(),
    };
    Ok(SavedProvider {
        result,
        hermes_target_failures,
    })
}

/// Save an edited provider. `targets` replaces its ticked targets; `None` keeps them.
pub fn update_provider(
    state: &AppState,
    original_id: Option<&str>,
    provider: Provider,
    targets: Option<Vec<String>>,
) -> Result<SavedProvider, AppError> {
    if let Some(targets) = &targets {
        let saved_id = original_id.unwrap_or(&provider.id);
        check_targets(Some(saved_id), &provider, targets)?;
    }
    let updated = ProviderService::update_hermes(state, original_id, provider, targets);
    let (result, hermes_target_failures) = match updated {
        Ok(result) => (result, Vec::new()),
        Err(AppError::HermesTargets(failures)) => (ProviderMutationResult::UNCHANGED, failures),
        Err(error) => return Err(error),
    };
    Ok(SavedProvider {
        result,
        hermes_target_failures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Database;
    use crate::services::provider::sync_additive_app_to_live;
    use crate::test_support::TestHome;
    use serde_json::json;
    use serial_test::serial;
    use std::fs;
    use std::sync::Arc;

    const CONFIG: &str = "\
# hand-written note
model:
  default: other-model
  provider: other
custom_providers:
- name: other
  base_url: https://other.example/v1
";

    struct Homes {
        state: AppState,
        home: TestHome,
    }

    impl Homes {
        /// Root home plus the profiles `alpha` and `beta`, all with [`CONFIG`].
        fn new() -> Self {
            let home = TestHome::new();
            let homes = Self {
                state: AppState::new(Arc::new(Database::memory().unwrap())),
                home,
            };
            assert_eq!(hermes_config::get_hermes_dir(), homes.root());
            for dir in [homes.root(), homes.profile("alpha"), homes.profile("beta")] {
                write_config(&dir, CONFIG);
            }
            homes
        }

        fn root(&self) -> PathBuf {
            self.home.path().join(".hermes")
        }

        fn profile(&self, name: &str) -> PathBuf {
            self.root().join("profiles").join(name)
        }

        fn add(&self, to_primary: bool, targets: &[&Path]) -> SavedProvider {
            add_provider(
                &self.state,
                acme("https://a.example/v1"),
                to_primary,
                Some(ids(targets)),
            )
            .unwrap()
        }

        fn edit(&self, url: &str, targets: Option<Vec<String>>) -> Result<SavedProvider, AppError> {
            update_provider(&self.state, None, acme(url), targets)
        }

        fn saved_url(&self) -> Option<String> {
            self.state
                .db
                .get_provider_by_id("acme", &AppType::Hermes)
                .unwrap()
                .map(|p| p.settings_config["base_url"].as_str().unwrap().to_string())
        }

        fn listed(&self, name: &str) -> HermesTarget {
            list_targets(Some(&acme("https://a.example/v1")))
                .into_iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("{name} is not listed"))
        }
    }

    fn write_config(dir: &Path, yaml: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("config.yaml"), yaml).unwrap();
    }

    fn config(dir: &Path) -> String {
        fs::read_to_string(dir.join("config.yaml")).unwrap()
    }

    /// `base_url` of every `acme` entry in the config at `dir`.
    fn acme_urls(dir: &Path) -> Vec<String> {
        hermes_config::read_hermes_config_in(dir).unwrap()["custom_providers"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter(|p| p["name"].as_str() == Some("acme"))
            .map(|p| p["base_url"].as_str().unwrap().to_string())
            .collect()
    }

    fn ids(paths: &[&Path]) -> Vec<String> {
        paths.iter().map(|p| p.display().to_string()).collect()
    }

    fn acme(url: &str) -> Provider {
        Provider::with_id(
            "acme".into(),
            "Acme".into(),
            json!({ "base_url": url, "api_key": "k", "models": [{ "id": "m1" }] }),
            None,
        )
    }

    fn names() -> Vec<String> {
        list_targets(None).into_iter().map(|t| t.name).collect()
    }

    // ---- detection ----

    #[test]
    #[serial]
    fn lists_the_root_and_live_profiles_only() {
        let homes = Homes::new();
        // Leftovers Hermes does not treat as profiles.
        fs::create_dir_all(homes.profile("empty")).unwrap();
        write_config(&homes.profile("Bad Name"), CONFIG);
        write_config(&homes.profile("deleted"), CONFIG);
        fs::create_dir_all(homes.profile(".deleted")).unwrap();
        fs::write(homes.profile(".deleted").join("deleted"), "").unwrap();
        // Any identity file makes a profile.
        fs::create_dir_all(homes.profile("soul")).unwrap();
        fs::write(homes.profile("soul").join("SOUL.md"), "hi").unwrap();

        assert_eq!(names(), ["default", "alpha", "beta", "soul"]);
        let primary = homes.listed("default");
        assert_eq!(primary.kind, HermesTargetKind::Primary);
        assert_eq!(primary.path, homes.root().display().to_string());
    }

    #[test]
    #[serial]
    fn a_profile_as_primary_still_offers_the_root_and_its_siblings() {
        let homes = Homes::new();
        crate::settings::update_settings(crate::settings::AppSettings {
            hermes_config_dir: Some(homes.profile("alpha").display().to_string()),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(names(), ["alpha", "default", "beta"]);
        assert_eq!(homes.listed("alpha").kind, HermesTargetKind::Primary);
        assert_eq!(homes.listed("default").kind, HermesTargetKind::Profile);
    }

    // ---- custom targets ----

    #[test]
    #[serial]
    fn custom_target_must_be_another_hermes_home() {
        let homes = Homes::new();
        let outside = homes.home.path().join("work");
        let missing = homes.home.path().join("nowhere");
        fs::create_dir_all(&outside).unwrap();
        let text = |p: &Path| p.display().to_string();
        let error = |name: &str, path: &str| add_custom_target(name, path).unwrap_err().to_string();

        assert!(error("work", "relative/path").contains("absolute"));
        assert!(error("work", &text(&missing)).contains("does not exist"));
        assert!(error("work", &text(&outside)).contains("not a Hermes folder"));
        assert!(error(" ", &text(&outside)).contains("name"));

        write_config(&outside, CONFIG);
        assert!(error("alpha", &text(&outside)).contains("name"));
        add_custom_target("work", &text(&outside)).unwrap();
        assert_eq!(names(), ["default", "alpha", "beta", "work"]);
        assert_eq!(homes.listed("work").kind, HermesTargetKind::Custom);

        assert!(error("again", &text(&outside)).contains("already"));
        assert!(error("again", &text(&homes.root())).contains("already"));
        assert!(error("again", &text(&homes.profile("beta"))).contains("already"));
        #[cfg(unix)]
        {
            let link = homes.home.path().join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(error("again", &text(&link)).contains("already"));
        }
    }

    #[test]
    #[serial]
    fn removing_a_custom_target_forgets_it_and_leaves_the_folder_alone() {
        let homes = Homes::new();
        let outside = homes.home.path().join("work");
        write_config(&outside, CONFIG);
        add_custom_target("work", &outside.display().to_string()).unwrap();
        homes.add(false, &[&outside]);
        let before = config(&outside);
        assert_eq!(acme_urls(&outside), ["https://a.example/v1"]);

        remove_custom_target(&outside.display().to_string()).unwrap();

        assert_eq!(names(), ["default", "alpha", "beta"]);
        homes.edit("https://b.example/v1", None).unwrap();
        assert_eq!(config(&outside), before);
    }

    #[test]
    #[serial]
    fn targets_and_ticks_survive_a_restart() {
        let homes = Homes::new();
        let outside = homes.home.path().join("work");
        write_config(&outside, CONFIG);
        add_custom_target("work", &outside.display().to_string()).unwrap();
        homes.add(false, &[&homes.profile("alpha"), &outside]);

        crate::settings::reload_settings().unwrap();

        assert!(homes.listed("work").selected);
        assert!(homes.listed("alpha").selected);
        assert!(!homes.listed("beta").selected);
    }

    // ---- lifecycle ----

    #[test]
    #[serial]
    fn without_ticks_only_the_primary_config_is_written() {
        let homes = Homes::new();
        homes.add(true, &[]);
        homes.edit("https://b.example/v1", None).unwrap();
        assert_eq!(acme_urls(&homes.root()), ["https://b.example/v1"]);
        assert_eq!(config(&homes.profile("alpha")), CONFIG);
        assert_eq!(config(&homes.profile("beta")), CONFIG);
    }

    #[test]
    #[serial]
    fn a_provider_can_live_in_an_extra_target_only() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        let saved = homes.add(false, &[&alpha]);
        assert_eq!(saved.hermes_target_failures, []);
        assert_eq!(acme_urls(&alpha), ["https://a.example/v1"]);
        assert_eq!(homes.listed("alpha").status, HermesTargetStatus::Added);

        homes.edit("https://b.example/v1", None).unwrap();
        assert_eq!(acme_urls(&alpha), ["https://b.example/v1"]);
        assert_eq!(homes.listed("alpha").status, HermesTargetStatus::Differs);

        // Sync puts back an entry changed behind CC Switch's back.
        write_config(&alpha, CONFIG);
        assert_eq!(homes.listed("alpha").status, HermesTargetStatus::NotAdded);
        sync_additive_app_to_live(&homes.state, &AppType::Hermes).unwrap();
        assert_eq!(acme_urls(&alpha), ["https://b.example/v1"]);
        assert!(config(&alpha).starts_with(CONFIG), "{}", config(&alpha));

        ProviderService::delete(&homes.state, AppType::Hermes, "acme").unwrap();
        assert_eq!(config(&alpha), CONFIG);
        for untouched in [homes.root(), homes.profile("beta")] {
            assert_eq!(config(&untouched), CONFIG);
        }

        // The ticks went with the provider: adding the id again writes nowhere else.
        add_provider(&homes.state, acme("https://c.example/v1"), true, None).unwrap();
        homes.edit("https://d.example/v1", None).unwrap();
        assert_eq!(config(&alpha), CONFIG);
    }

    #[test]
    #[serial]
    fn leftover_ticks_do_not_apply_to_a_new_provider() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(false, &[&alpha]);
        // The row disappears without a delete, e.g. a restored database.
        homes
            .state
            .db
            .delete_provider(&AppType::Hermes, "acme")
            .unwrap();
        let before = config(&alpha);
        add_provider(&homes.state, acme("https://c.example/v1"), true, None).unwrap();
        homes.edit("https://d.example/v1", None).unwrap();
        assert_eq!(config(&alpha), before);
    }

    #[test]
    #[serial]
    fn unticking_removes_only_that_entry() {
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(true, &[&alpha, &beta]);

        homes
            .edit("https://b.example/v1", Some(ids(&[&beta])))
            .unwrap();

        assert_eq!(config(&alpha), CONFIG);
        assert_eq!(acme_urls(&beta), ["https://b.example/v1"]);
        assert_eq!(acme_urls(&homes.root()), ["https://b.example/v1"]);
    }

    #[test]
    #[serial]
    fn a_target_using_the_provider_as_default_keeps_it() {
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(true, &[&alpha, &beta]);
        write_config(
            &beta,
            &config(&beta).replace("provider: other", "provider: acme"),
        );
        let before = [config(&homes.root()), config(&alpha), config(&beta)];

        let untick = homes
            .edit("https://b.example/v1", Some(Vec::new()))
            .unwrap_err()
            .to_string();
        let delete = ProviderService::delete(&homes.state, AppType::Hermes, "acme")
            .unwrap_err()
            .to_string();

        assert!(
            untick.contains("beta") && !untick.contains("alpha"),
            "{untick}"
        );
        assert!(delete.contains("beta"), "{delete}");
        let after = [config(&homes.root()), config(&alpha), config(&beta)];
        assert_eq!(after, before);
        assert_eq!(homes.saved_url().as_deref(), Some("https://a.example/v1"));
    }

    #[test]
    #[serial]
    fn one_failing_target_does_not_stop_the_others() {
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(true, &[&alpha, &beta]);
        write_config(&alpha, "custom_providers: [unclosed\n");

        let saved = homes.edit("https://b.example/v1", None).unwrap();

        let failed: Vec<_> = saved
            .hermes_target_failures
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(failed, ["alpha"]);
        assert_eq!(acme_urls(&beta), ["https://b.example/v1"]);
        assert_eq!(acme_urls(&homes.root()), ["https://b.example/v1"]);
        assert_eq!(homes.saved_url().as_deref(), Some("https://b.example/v1"));
        assert_eq!(
            homes.listed("alpha").status,
            HermesTargetStatus::Unavailable
        );

        // A failed removal keeps the provider, so deleting can be tried again.
        let delete = ProviderService::delete(&homes.state, AppType::Hermes, "acme")
            .unwrap_err()
            .to_string();
        assert!(delete.contains("alpha"), "{delete}");
        assert!(homes.saved_url().is_some());
        write_config(&alpha, CONFIG);
        ProviderService::delete(&homes.state, AppType::Hermes, "acme").unwrap();
        assert!(homes.saved_url().is_none());
        assert_eq!(config(&beta), CONFIG);
    }

    #[test]
    #[serial]
    fn a_broken_primary_does_not_stop_the_extra_targets() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(true, &[&alpha]);
        // Reads fine, but the entry belongs to the read-only `providers:` dict.
        write_config(
            &homes.root(),
            "providers:\n  acme:\n    base_url: https://x.example\n",
        );

        assert!(homes.edit("https://b.example/v1", None).is_err());
        assert_eq!(acme_urls(&alpha), ["https://b.example/v1"]);
    }

    #[test]
    #[serial]
    fn a_deleted_profile_is_not_recreated() {
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(false, &[&alpha, &beta]);
        fs::remove_dir_all(&alpha).unwrap();
        // Hermes also keeps the folder of some deleted profiles and only marks them.
        fs::create_dir_all(homes.profile(".deleted")).unwrap();
        fs::write(homes.profile(".deleted").join("beta"), "").unwrap();
        let beta_before = config(&beta);

        let saved = homes.edit("https://b.example/v1", None).unwrap();

        assert_eq!(saved.hermes_target_failures.len(), 2);
        assert!(!alpha.exists());
        assert_eq!(config(&beta), beta_before);
        for name in ["alpha", "beta"] {
            let target = homes.listed(name);
            assert_eq!(target.status, HermesTargetStatus::Unavailable);
            assert!(target.selected);
        }
        // It can still be unticked, and the provider deleted.
        homes
            .edit("https://b.example/v1", Some(ids(&[&beta])))
            .unwrap();
        ProviderService::delete(&homes.state, AppType::Hermes, "acme").unwrap();
        assert!(!alpha.exists());
        assert_eq!(names(), ["default"]);
    }

    #[test]
    #[serial]
    fn a_target_defining_the_provider_itself_can_still_be_unticked() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        // Hermes' own `providers:` dict, which CC Switch does not edit.
        let own = "providers:\n  acme:\n    base_url: https://x.example\n";
        write_config(&alpha, own);
        let saved = homes.add(false, &[&alpha]);
        assert_eq!(saved.hermes_target_failures[0].name, "alpha");

        let saved = homes
            .edit("https://b.example/v1", Some(Vec::new()))
            .unwrap();

        assert_eq!(saved.hermes_target_failures, []);
        assert!(!homes.listed("alpha").selected);
        assert_eq!(config(&alpha), own);
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn a_read_only_target_is_named_and_the_others_are_written() {
        use std::os::unix::fs::PermissionsExt;
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(true, &[&alpha, &beta]);
        fs::set_permissions(&alpha, fs::Permissions::from_mode(0o500)).unwrap();
        let saved = homes.edit("https://b.example/v1", None);
        fs::set_permissions(&alpha, fs::Permissions::from_mode(0o700)).unwrap();

        let failures = saved.unwrap().hermes_target_failures;
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name, "alpha");
        assert_eq!(acme_urls(&alpha), ["https://a.example/v1"]);
        assert_eq!(acme_urls(&beta), ["https://b.example/v1"]);
        assert_eq!(acme_urls(&homes.root()), ["https://b.example/v1"]);
    }

    #[test]
    #[serial]
    fn cards_get_the_names_of_their_extra_targets() {
        let homes = Homes::new();
        homes.add(true, &[&homes.profile("alpha"), &homes.profile("beta")]);
        let names = provider_target_names();
        assert_eq!(names.len(), 1);
        assert_eq!(names["acme"], ["alpha", "beta"]);
    }

    #[test]
    #[serial]
    fn only_listed_folders_can_be_ticked() {
        let homes = Homes::new();
        let outside = homes.home.path().join("work");
        write_config(&outside, CONFIG);
        homes.add(true, &[]);
        assert!(homes
            .edit("https://b.example/v1", Some(ids(&[&outside])))
            .is_err());
        assert_eq!(config(&outside), CONFIG);
    }

    #[test]
    #[serial]
    fn the_key_of_a_ticked_provider_cannot_change() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(false, &[&alpha]);
        let before = config(&alpha);
        let mut renamed = acme("https://a.example/v1");
        renamed.id = "renamed".into();
        assert!(update_provider(&homes.state, Some("acme"), renamed, None).is_err());
        assert_eq!(config(&alpha), before);
        assert!(homes.saved_url().is_some());
    }

    #[test]
    #[serial]
    fn a_refused_edit_leaves_ticks_and_targets_alone() {
        let homes = Homes::new();
        let (alpha, beta) = (homes.profile("alpha"), homes.profile("beta"));
        homes.add(false, &[&alpha]);
        let before = [config(&alpha), config(&beta)];
        // An unreadable primary config stops the edit before the row is saved.
        write_config(&homes.root(), "custom_providers: [unclosed\n");
        let mut edited = acme("https://b.example/v1");
        edited
            .meta
            .get_or_insert_with(Default::default)
            .live_config_managed = Some(true);

        assert!(update_provider(&homes.state, None, edited, Some(ids(&[&beta]))).is_err());

        assert_eq!(homes.saved_url().as_deref(), Some("https://a.example/v1"));
        assert_eq!([config(&alpha), config(&beta)], before);
        assert_eq!(
            crate::settings::hermes_provider_targets("acme"),
            ids(&[&alpha])
        );
    }

    #[test]
    #[serial]
    fn a_failed_delete_leaves_the_extra_targets_alone() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(true, &[&alpha]);
        let before = config(&alpha);
        write_config(&homes.root(), "custom_providers: [unclosed\n");

        assert!(ProviderService::delete(&homes.state, AppType::Hermes, "acme").is_err());

        assert!(homes.saved_url().is_some());
        assert_eq!(config(&alpha), before);
        assert!(homes.listed("alpha").selected);
    }

    #[test]
    #[serial]
    fn a_provider_can_be_renamed_and_ticked_in_one_save() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(false, &[]);
        let mut renamed = acme("https://a.example/v1");
        renamed.id = "renamed".into();

        let saved = update_provider(&homes.state, Some("acme"), renamed, Some(ids(&[&alpha])));

        assert_eq!(saved.unwrap().hermes_target_failures, []);
        assert!(config(&alpha).contains("name: renamed"));
        assert!(is_ticked("renamed") && !is_ticked("acme"));
    }

    #[test]
    #[serial]
    fn a_rename_does_not_follow_ticks_left_under_the_new_key() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(false, &[]);
        // Left behind by a provider that is gone, e.g. after restoring a database.
        store_ticks("renamed", ids(&[&alpha])).unwrap();
        let mut renamed = acme("https://a.example/v1");
        renamed.id = "renamed".into();

        update_provider(&homes.state, Some("acme"), renamed, None).unwrap();

        assert_eq!(config(&alpha), CONFIG);
        assert!(!is_ticked("renamed"));
    }

    #[test]
    #[serial]
    fn a_new_provider_does_not_take_over_an_entry_a_target_already_has() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        let own = format!("{CONFIG}- name: acme\n  base_url: https://own.example/v1\n");
        write_config(&alpha, &own);

        let error = add_provider(
            &homes.state,
            acme("https://a.example/v1"),
            true,
            Some(ids(&[&alpha])),
        )
        .unwrap_err()
        .to_string();

        assert!(error.contains("alpha") && error.contains("acme"), "{error}");
        assert!(homes.saved_url().is_none());
        assert_eq!(config(&alpha), own);
        assert_eq!(config(&homes.root()), CONFIG);

        // The same goes for the new key of a renamed provider.
        let mut old = acme("https://a.example/v1");
        old.id = "old".into();
        add_provider(&homes.state, old, false, None).unwrap();
        let renamed = acme("https://a.example/v1");
        assert!(update_provider(&homes.state, Some("old"), renamed, Some(ids(&[&alpha]))).is_err());
        assert_eq!(config(&alpha), own);
        assert!(homes.saved_url().is_none());
    }

    #[test]
    #[serial]
    fn a_ticked_target_that_became_the_primary_is_left_to_the_primary() {
        let homes = Homes::new();
        let alpha = homes.profile("alpha");
        homes.add(false, &[&alpha]);
        crate::settings::set_hermes_config_dir_for_test(&alpha);

        assert_eq!(homes.listed("alpha").kind, HermesTargetKind::Primary);
        // Unticking everything must not take the provider out of the primary config.
        homes
            .edit("https://b.example/v1", Some(Vec::new()))
            .unwrap();
        assert_eq!(acme_urls(&alpha), ["https://b.example/v1"]);
    }
}
