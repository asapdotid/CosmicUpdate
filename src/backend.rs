// SPDX-License-Identifier: GPL-3.0-only
//
// Update discovery backend.
//
// System (apt/rpm/...) updates are queried through PackageKit over D-Bus, the
// same mechanism the COSMIC Store uses. Flatpak app updates are queried with
// the `flatpak` CLI. Both run without root for *checking*; refreshing the
// system package cache triggers a polkit prompt handled by the desktop agent.

use std::time::Duration;

use futures::StreamExt;

/// Where an update comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    System,
    Flatpak,
}

/// What `PackageKit` intends to do with a package when the update list is
/// applied. aptcc's `GetUpdates` resolves a full dist-upgrade, so alongside
/// plain upgrades it also reports packages that will be newly pulled in,
/// removed (e.g. superseded by a renamed driver series) or held back.
/// Only `Update` and `Install` ids may be handed to `UpdatePackages`: passing
/// a `Remove` id asks apt to *install* that package, which collides with its
/// replacement and fails the whole transaction with "unmet dependencies".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Update,
    Install,
    Remove,
    Blocked,
}

impl Action {
    /// Whether this item should be part of the install transaction.
    #[must_use]
    pub fn installable(self) -> bool {
        matches!(self, Action::Update | Action::Install)
    }

    /// Map a `PackageKit` `PkInfoEnum` (low 16 bits of the `Package` signal's
    /// `info`; aptcc packs the update severity into the high bits).
    fn from_pk_info(info: u32) -> Self {
        match info & 0xFFFF {
            9 => Action::Blocked,      // PK_INFO_ENUM_BLOCKED (kept back)
            12 => Action::Install,     // PK_INFO_ENUM_INSTALLING (new package)
            13 | 15 => Action::Remove, // PK_INFO_ENUM_REMOVING / OBSOLETING
            _ => Action::Update,
        }
    }
}

/// A single pending update.
#[derive(Debug, Clone)]
pub struct UpdateItem {
    pub name: String,
    pub version: String,
    pub summary: String,
    pub source: Source,
    /// Full `PackageKit` id ("name;version;arch;data") for system updates — needed
    /// to drive an in-place update transaction. Empty for flatpak (which we
    /// update as a whole).
    pub package_id: String,
    pub action: Action,
    /// Flatpak installation queried for this ref; empty for system packages.
    pub installation: &'static str,
}

/// Progress events emitted while installing updates.
#[derive(Debug, Clone)]
pub enum InstallEvent {
    /// Overall completion fraction in `0.0..=1.0`.
    Progress(f32),
    /// The install finished; `Err` carries a human-readable failure summary.
    Done(Result<(), String>),
}

/// The result of a check: the updates found plus any non-fatal errors so the
/// UI can show partial results (e.g. flatpak worked but `PackageKit` failed).
#[derive(Debug, Clone, Default)]
pub struct UpdateReport {
    pub system: Vec<UpdateItem>,
    pub flatpak: Vec<UpdateItem>,
    pub errors: Vec<String>,
}

impl UpdateReport {
    /// Number of updates that will actually be installed. Removals and
    /// held-back packages are side effects of the upgrade, not updates.
    #[must_use]
    pub fn total(&self) -> usize {
        self.installable_system().count() + self.flatpak.len()
    }

    pub fn installable_system(&self) -> impl Iterator<Item = &UpdateItem> {
        self.system.iter().filter(|i| i.action.installable())
    }

    pub fn system_with(&self, action: Action) -> impl Iterator<Item = &UpdateItem> {
        self.system.iter().filter(move |i| i.action == action)
    }
}

// PackageKit's daemon object: hands out per-request transaction objects.
#[zbus::proxy(
    interface = "org.freedesktop.PackageKit",
    default_service = "org.freedesktop.PackageKit",
    default_path = "/org/freedesktop/PackageKit"
)]
trait PackageKit {
    fn create_transaction(&self) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;

    /// Broadcast whenever the set of available updates may have changed — e.g.
    /// right after the COSMIC Store (or anything else) installs updates. This is
    /// how the applet learns to refresh itself without waiting for its timer.
    #[zbus(signal)]
    fn updates_changed(&self) -> zbus::Result<()>;
}

// A transaction is bound to the connection that created it, so the same
// `zbus::Connection` must issue both `create_transaction` and the call below.
#[zbus::proxy(
    interface = "org.freedesktop.PackageKit.Transaction",
    default_service = "org.freedesktop.PackageKit"
)]
trait PkTransaction {
    /// `filter` is a `PkBitfield`; `1 << PK_FILTER_ENUM_NONE` (== 2) means no filter.
    fn get_updates(&self, filter: u64) -> zbus::Result<()>;
    fn refresh_cache(&self, force: bool) -> zbus::Result<()>;
    /// Install the given package ids. `transaction_flags` is a `PkBitfield`.
    fn update_packages(&self, transaction_flags: u64, package_ids: &[&str]) -> zbus::Result<()>;
    /// Hints for the daemon. `interactive=true` lets the polkit agent show a
    /// prompt rather than failing silently when authorization is needed.
    fn set_hints(&self, hints: &[&str]) -> zbus::Result<()>;

    /// Overall completion percentage (0–100, or 101 when unknown).
    #[zbus(property)]
    fn percentage(&self) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn package(&self, info: u32, package_id: String, summary: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn item_progress(&self, package_id: String, status: u32, percentage: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn finished(&self, exit: u32, runtime: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn error_code(&self, code: u32, details: String) -> zbus::Result<()>;
}

const PK_FILTER_NONE: u64 = 1 << 1;
// PK_TRANSACTION_FLAG_ENUM_ONLY_TRUSTED — only install signed packages, the same
// flag the COSMIC Store uses for its update transactions.
const PK_FLAG_ONLY_TRUSTED: u64 = 1 << 1;
// PK_EXIT_ENUM_SUCCESS; all other Finished statuses represent incomplete work.
const PK_EXIT_SUCCESS: u32 = 1;
const CHECK_TIMEOUT: Duration = Duration::from_secs(180);

/// Build a fresh transaction proxy on the given connection.
async fn new_transaction<'a>(
    conn: &zbus::Connection,
    pk: &PackageKitProxy<'a>,
) -> zbus::Result<PkTransactionProxy<'a>> {
    let path = pk.create_transaction().await?;
    PkTransactionProxy::builder(conn).path(path)?.build().await
}

/// Ask `PackageKit` for available system updates (reads the local cache).
async fn pk_get_updates(conn: &zbus::Connection) -> zbus::Result<Vec<UpdateItem>> {
    let pk = PackageKitProxy::new(conn).await?;
    let tx = new_transaction(conn, &pk).await?;

    // Subscribe before issuing the call so no signal is missed.
    let mut packages = tx.receive_package().await?;
    let mut finished = tx.receive_finished().await?;
    let mut errors = tx.receive_error_code().await?;

    tx.get_updates(PK_FILTER_NONE).await?;

    let mut items = Vec::new();
    let mut error = None;
    loop {
        tokio::select! {
            biased;
            Some(sig) = packages.next() => {
                if let Ok(args) = sig.args() {
                    let action = Action::from_pk_info(*args.info());
                    // package_id is "name;version;arch;data"
                    let id = args.package_id().clone();
                    let mut parts = id.splitn(4, ';');
                    let name = parts.next().unwrap_or_default().to_string();
                    // For a removal the id carries the (never-installed)
                    // candidate version, which would only mislead.
                    let version = if action == Action::Remove {
                        String::new()
                    } else {
                        parts.next().unwrap_or_default().to_string()
                    };
                    items.push(UpdateItem {
                        name,
                        version,
                        summary: args.summary().clone(),
                        source: Source::System,
                        package_id: id,
                        action,
                        installation: "",
                    });
                }
            }
            Some(sig) = errors.next() => {
                error = Some(sig.args()?.details().clone());
            }
            Some(sig) = finished.next() => {
                let exit = *sig.args()?.exit();
                if let Some(details) = error {
                    return Err(zbus::Error::Failure(format!("PackageKit: {details}")));
                }
                if exit != PK_EXIT_SUCCESS {
                    return Err(zbus::Error::Failure(format!("PackageKit transaction failed (exit {exit})")));
                }
                break;
            }
            else => return Err(zbus::Error::Failure("PackageKit transaction ended without a Finished signal".into())),
        }
    }

    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

/// Refresh the system package cache (downloads new metadata). Requires polkit
/// authorization, which the COSMIC desktop's polkit agent prompts for.
async fn pk_refresh_cache(conn: &zbus::Connection) -> zbus::Result<()> {
    let pk = PackageKitProxy::new(conn).await?;
    let tx = new_transaction(conn, &pk).await?;
    tx.set_hints(&["interactive=true"]).await?;

    let mut finished = tx.receive_finished().await?;
    let mut errors = tx.receive_error_code().await?;

    tx.refresh_cache(true).await?;

    let mut error = None;
    loop {
        tokio::select! {
            biased;
            Some(sig) = errors.next() => {
                error = Some(sig.args()?.details().clone());
            }
            Some(sig) = finished.next() => {
                let exit = *sig.args()?.exit();
                if let Some(details) = error {
                    return Err(zbus::Error::Failure(format!("refresh: {details}")));
                }
                if exit != PK_EXIT_SUCCESS {
                    return Err(zbus::Error::Failure(format!("refresh failed (exit {exit})")));
                }
                return Ok(());
            }
            else => return Err(zbus::Error::Failure("refresh ended without a Finished signal".into())),
        }
    }
}

/// Full system path: optionally refresh, then read the update list.
async fn system_updates(refresh: bool) -> (Result<Vec<UpdateItem>, String>, Option<String>) {
    let conn = match zbus::Connection::system().await {
        Ok(conn) => conn,
        Err(e) => return (Err(format!("D-Bus connection failed: {e}")), None),
    };

    let refresh_error = if refresh {
        pk_refresh_cache(&conn)
            .await
            .err()
            .map(|e| format!("System cache refresh failed: {e}"))
    } else {
        None
    };

    (
        pk_get_updates(&conn)
            .await
            .map_err(|e| format!("Could not read system updates ({e})")),
        refresh_error,
    )
}

/// Query only remotes with installed refs, avoiding unrelated remote metadata.
async fn flatpak_updates(installation: &'static str) -> Result<Vec<UpdateItem>, String> {
    let output = tokio::process::Command::new("flatpak")
        .args(["list", installation, "--all", "--columns=origin"])
        .kill_on_drop(true)
        .output()
        .await;

    let output = match output {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("flatpak failed to start: {e}")),
    };
    if !output.status.success() {
        return Err(format!(
            "flatpak {installation}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let remotes = flatpak_remotes(&stdout);
    let mut updates = Vec::new();
    for remote in remotes {
        let output = tokio::process::Command::new("flatpak")
            .args([
                "remote-ls",
                "--updates",
                installation,
                // `name` is human-readable; `application` is the fallback ID.
                "--columns=name,application,version",
                "--",
                remote,
            ])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| format!("flatpak failed to start: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "flatpak {installation} {remote}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        updates.extend(parse_flatpak_updates(
            &String::from_utf8_lossy(&output.stdout),
            installation,
        ));
    }
    Ok(updates)
}

fn flatpak_remotes(stdout: &str) -> std::collections::BTreeSet<&str> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|origin| !origin.is_empty() && *origin != "-")
        .collect()
}

fn parse_flatpak_updates(stdout: &str, installation: &'static str) -> Vec<UpdateItem> {
    let mut items = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        // `--columns` output is tab-separated. Names can contain spaces, so we
        // must split on tabs rather than whitespace.
        let mut cols = line.split('\t');
        let name = cols.next().unwrap_or_default().trim();
        let app_id = cols.next().unwrap_or_default().trim();
        let version = cols.next().unwrap_or_default().trim();
        // Prefer the friendly name; fall back to the application ID.
        let display = if name.is_empty() { app_id } else { name };
        if display.is_empty() {
            continue;
        }
        items.push(UpdateItem {
            name: display.to_string(),
            version: version.to_string(),
            summary: String::new(),
            source: Source::Flatpak,
            package_id: String::new(),
            action: Action::Update,
            installation,
        });
    }
    items
}

/// Check both sources concurrently. Never fails as a whole — partial failures
/// are collected in `errors`.
pub async fn check_for_updates(refresh: bool) -> UpdateReport {
    let system = async {
        tokio::time::timeout(CHECK_TIMEOUT, system_updates(refresh))
            .await
            .unwrap_or_else(|_| (Err("Timed out checking for system updates".into()), None))
    };
    let flatpak = |installation| async move {
        tokio::time::timeout(CHECK_TIMEOUT, flatpak_updates(installation))
            .await
            .unwrap_or_else(|_| Err(format!("Timed out checking flatpak {installation} updates")))
    };
    let ((system, refresh_error), user, system_flatpak) =
        tokio::join!(system, flatpak("--user"), flatpak("--system"));

    let mut report = UpdateReport::default();
    if let Some(error) = refresh_error {
        report.errors.push(error);
    }
    match system {
        Ok(v) => report.system = v,
        Err(e) => report.errors.push(e),
    }
    for result in [user, system_flatpak] {
        match result {
            Ok(v) => report.flatpak.extend(v),
            Err(e) => report.errors.push(e),
        }
    }
    report.flatpak.sort_by_cached_key(|a| a.name.to_lowercase());
    report
}

/// Install the given system package ids via `PackageKit`. Authorization is
/// requested through polkit (the COSMIC agent shows the prompt). `on_progress`
/// is called with this step's completion fraction (0.0..=1.0).
async fn pk_update_packages(
    conn: &zbus::Connection,
    package_ids: &[String],
    on_progress: impl Fn(f32),
) -> Result<(), String> {
    let pk = PackageKitProxy::new(conn)
        .await
        .map_err(|e| format!("D-Bus connection failed: {e}"))?;
    let tx = new_transaction(conn, &pk)
        .await
        .map_err(|e| format!("Could not create update transaction ({e})"))?;

    // Let the polkit agent prompt for authorization instead of failing silently.
    tx.set_hints(&["interactive=true"])
        .await
        .map_err(|e| format!("Could not set authorization hint: {e}"))?;

    // Subscribe before issuing the call so no signal is missed.
    let mut finished = tx.receive_finished().await.map_err(|e| e.to_string())?;
    let mut errors = tx.receive_error_code().await.map_err(|e| e.to_string())?;
    let mut progress = tx
        .receive_item_progress()
        .await
        .map_err(|e| e.to_string())?;

    let ids: Vec<&str> = package_ids.iter().map(String::as_str).collect();
    tx.update_packages(PK_FLAG_ONLY_TRUSTED, &ids)
        .await
        .map_err(|e| format!("Could not start update ({e})"))?;

    let mut error = None;
    loop {
        tokio::select! {
            biased;
            Some(sig) = errors.next() => {
                error = Some(sig.args().map_or_else(
                    |_| "Update failed".to_string(),
                    |args| format!("Update failed: {}", args.details()),
                ));
            }
            Some(sig) = finished.next() => {
                let exit = *sig.args().map_err(|e| e.to_string())?.exit();
                if let Some(error) = error {
                    return Err(error);
                }
                if exit != PK_EXIT_SUCCESS {
                    return Err(format!("Update failed (PackageKit exit {exit})"));
                }
                break;
            }
            // PackageKit reports overall progress through the Percentage property;
            // re-read it whenever an item makes progress.
            Some(_) = progress.next() => {
                if let Ok(pct) = tx.percentage().await
                    && let Ok(pct) = u8::try_from(pct)
                    && pct <= 100
                {
                    on_progress(f32::from(pct) / 100.0);
                }
            }
            else => return Err("Update ended without a Finished signal".into()),
        }
    }
    Ok(())
}

/// Update every flatpak ref that has a pending update. The flatpak system helper
/// handles its own polkit authorization for system-wide installs.
async fn flatpak_update(installation: &str) -> Result<(), String> {
    let output = tokio::process::Command::new("flatpak")
        .args(["update", "--noninteractive", installation])
        .output()
        .await;

    let output = match output {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("flatpak is no longer installed".into());
        }
        Err(e) => return Err(format!("flatpak failed to start: {e}")),
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("flatpak update {installation}: {}", stderr.trim()));
    }
    Ok(())
}

/// Install the requested updates in the background, streaming progress events.
///
/// System updates are installed first (weighted to the first half of the bar
/// when flatpaks follow), then flatpaks. Partial failures are collected and
/// reported together so one source failing doesn't hide the other's success.
#[must_use]
pub fn install_updates(
    system_ids: Vec<String>,
    flatpak_installations: Vec<&'static str>,
) -> futures::channel::mpsc::UnboundedReceiver<InstallEvent> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    tokio::spawn(async move {
        let has_system = !system_ids.is_empty();
        let flatpak = !flatpak_installations.is_empty();
        // How much of the bar the system step fills before flatpak takes over.
        let sys_span = if !has_system {
            0.0
        } else if flatpak {
            0.5
        } else {
            1.0
        };

        let mut errors = Vec::new();

        if has_system {
            match zbus::Connection::system().await {
                Ok(conn) => {
                    let tx_p = tx.clone();
                    let result = pk_update_packages(&conn, &system_ids, move |f| {
                        let _ = tx_p.unbounded_send(InstallEvent::Progress(f * sys_span));
                    })
                    .await;
                    if let Err(e) = result {
                        errors.push(e);
                    }
                }
                Err(e) => errors.push(format!("D-Bus connection failed: {e}")),
            }
        }

        if flatpak {
            let _ = tx.unbounded_send(InstallEvent::Progress(sys_span));
            for installation in flatpak_installations {
                if let Err(e) = flatpak_update(installation).await {
                    errors.push(e);
                }
            }
            let _ = tx.unbounded_send(InstallEvent::Progress(1.0));
        }

        let result = if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        };
        let _ = tx.unbounded_send(InstallEvent::Done(result));
    });
    rx
}

/// A stream that yields once each time `PackageKit`'s set of updates changes
/// (e.g. after the COSMIC Store installs something). Lets the applet refresh
/// immediately instead of waiting for its periodic timer.
#[must_use]
pub fn updates_changed_stream() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    tokio::spawn(async move {
        let conn = match zbus::Connection::system().await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("updates-changed watch: D-Bus connection failed: {e}");
                return;
            }
        };
        let pk = match PackageKitProxy::new(&conn).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("updates-changed watch: proxy failed: {e}");
                return;
            }
        };
        let mut signals = match pk.receive_updates_changed().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("updates-changed watch: subscribe failed: {e}");
                return;
            }
        };
        while signals.next().await.is_some() {
            if tx.unbounded_send(()).is_err() {
                break;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_remotes_deduplicate_installed_origins() {
        let remotes = flatpak_remotes("flathub\nflathub\n fedora \n-\n\n");
        assert_eq!(
            remotes.into_iter().collect::<Vec<_>>(),
            ["fedora", "flathub"]
        );
        assert!(flatpak_remotes("").is_empty());
    }

    #[test]
    fn flatpak_rows_preserve_names_and_installation() {
        let items = parse_flatpak_updates(
            "My App\torg.example.App\t1.2\n\torg.example.Runtime\t\n\t\t\n",
            "--user",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "My App");
        assert_eq!(items[0].version, "1.2");
        assert_eq!(items[1].name, "org.example.Runtime");
        assert!(items.iter().all(|item| item.installation == "--user"));
    }

    #[test]
    fn packagekit_actions_exclude_removals_and_blocked_packages() {
        assert!(Action::from_pk_info(12).installable());
        assert!(Action::from_pk_info(8).installable());
        assert!(!Action::from_pk_info(13).installable());
        assert!(!Action::from_pk_info(15).installable());
        assert!(!Action::from_pk_info(9 | (3 << 16)).installable());
    }
}
