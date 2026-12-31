#![forbid(unsafe_code)]

//! Keeps the in-memory store on disk for a single-host deployment.
//!
//! The whole durable state is written to one JSON file shortly after a change,
//! through a temporary file and a rename, so a crash leaves either the old file
//! or the new one. A crash can lose up to [`SAVE_INTERVAL`] of writes. This is
//! for one process on one machine, not a substitute for the canonical database.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::sync::watch;

use crate::store::{Snapshot, Store, SNAPSHOT_VERSION};

pub const SAVE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("state file: {0}")]
    Io(#[from] std::io::Error),
    #[error("state file is not readable as state: {0}")]
    Format(#[from] serde_json::Error),
    #[error("state file has version {0}, which this build does not understand")]
    Version(u32),
    #[error("state writer stopped")]
    Writer,
}

#[derive(Clone, Debug)]
pub struct StateFile {
    path: PathBuf,
    healthy: Arc<AtomicBool>,
}

impl StateFile {
    /// Load the file into `store`, then write it back once to prove the
    /// location is writable. A damaged file is an error, never an empty start.
    ///
    /// # Errors
    /// Returns [`PersistenceError`] when the file exists but cannot be used, or
    /// cannot be written.
    pub async fn open(path: PathBuf, store: &Store) -> Result<Self, PersistenceError> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
                if snapshot.version != SNAPSHOT_VERSION {
                    return Err(PersistenceError::Version(snapshot.version));
                }
                store.restore(snapshot).await;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let file = Self {
            path,
            healthy: Arc::new(AtomicBool::new(true)),
        };
        file.save(store).await?;
        Ok(file)
    }

    /// Whether the most recent save succeeded. Feeds `/readyz`.
    #[must_use]
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    /// # Errors
    /// Returns [`PersistenceError`] when the state could not be written.
    pub async fn save(&self, store: &Store) -> Result<u64, PersistenceError> {
        let (revision, snapshot) = store.snapshot().await;
        let path = self.path.clone();
        let outcome = tokio::task::spawn_blocking(move || write_atomically(&path, &snapshot))
            .await
            .unwrap_or(Err(PersistenceError::Writer));
        self.healthy.store(outcome.is_ok(), Ordering::Release);
        outcome.map(|()| revision)
    }

    /// Save after changes until `drain` fires, then save once more.
    pub fn spawn(
        &self,
        store: Store,
        mut drain: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let file = self.clone();
        tokio::spawn(async move {
            let mut saved = None;
            loop {
                let stopping = tokio::select! {
                    () = tokio::time::sleep(SAVE_INTERVAL) => false,
                    _ = drain.changed() => true,
                };
                if saved != Some(store.revision()) {
                    match file.save(&store).await {
                        Ok(revision) => saved = Some(revision),
                        Err(error) => tracing::error!(%error, "state could not be saved"),
                    }
                }
                if stopping {
                    return;
                }
            }
        })
    }
}

fn write_atomically(path: &Path, snapshot: &Snapshot) -> Result<(), PersistenceError> {
    let temporary = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(&serde_json::to_vec(snapshot)?)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::domain::orgs::{Invitation, InvitationState, NewOrg, Org, OrgMember, OrgRole};
    use crate::domain::users::User;

    const AT: &str = "2026-01-01T00:00:00Z";

    fn path() -> PathBuf {
        std::env::temp_dir().join(format!("giw-state-{}.json", Uuid::new_v4()))
    }

    #[tokio::test]
    async fn accounts_organisations_and_invitation_digests_survive_a_restart() {
        let path = path();
        let store = Store::new(60_000, 16);
        let file = StateFile::open(path.clone(), &store).await.expect("opens");

        let user = User::create(Uuid::from_u128(1), "sub-1".to_owned(), None, AT.to_owned())
            .expect("valid user");
        let org = Org::create(
            Uuid::from_u128(2),
            NewOrg {
                slug: "acme".to_owned(),
                name: "Acme".to_owned(),
                verified_domain: None,
            },
            AT.to_owned(),
        )
        .expect("valid org");
        let (user_id, org_id) = (user.id, org.id);
        store.insert_user(user).await;
        store
            .insert_org(
                org,
                OrgMember {
                    org_id,
                    user_id,
                    role: OrgRole::Owner,
                    joined_at: AT.to_owned(),
                },
            )
            .await;
        store
            .insert_invitation(Invitation {
                id: Uuid::from_u128(3),
                org_id,
                email: "b@example.com".to_owned(),
                role: OrgRole::Member,
                state: InvitationState::Pending,
                created_at: AT.to_owned(),
                expires_at: AT.to_owned(),
                token_digest: [7; 32],
            })
            .await;
        file.save(&store).await.expect("saves");

        let restarted = Store::new(60_000, 16);
        StateFile::open(path.clone(), &restarted)
            .await
            .expect("reopens");
        assert!(restarted.slug_taken("acme").await);
        assert!(restarted.user_by_subject("sub-1").await.is_some());
        assert_eq!(
            restarted.primary_membership(user_id).await,
            Some((org_id, OrgRole::Owner))
        );
        assert_eq!(restarted.invitations(org_id).await[0].token_digest, [7; 32]);
        std::fs::remove_file(path).expect("cleans up");
    }

    #[tokio::test]
    async fn a_damaged_file_stops_startup_and_is_left_alone() {
        let path = path();
        std::fs::write(&path, b"{ not json").expect("writes");
        let outcome = StateFile::open(path.clone(), &Store::new(60_000, 16)).await;
        assert!(matches!(outcome, Err(PersistenceError::Format(_))));
        assert_eq!(std::fs::read(&path).expect("reads"), b"{ not json");
        std::fs::remove_file(path).expect("cleans up");
    }
}
