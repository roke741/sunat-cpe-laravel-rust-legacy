//! Write-once storage for invoicing artifacts.
//!
//! An artifact is identified by a document id and a kind. Once published, its
//! content never changes: replaying identical bytes succeeds, while different
//! bytes are rejected with [`io::ErrorKind::AlreadyExists`].

use std::fs::{self, DirBuilder};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tempfile::Builder;
use uuid::Uuid;

/// Kind of artifact stored for a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Artifact {
    DraftJson,
    SignedXml,
    SubmissionZip,
    CdrZip,
}

impl Artifact {
    /// Filename suffix. Changing a value orphans already stored artifacts.
    const fn suffix(self) -> &'static str {
        match self {
            Self::DraftJson => "draft.json",
            Self::SignedXml => "signed.xml",
            Self::SubmissionZip => "submission.zip",
            Self::CdrZip => "cdr.zip",
        }
    }
}

/// Synchronous, thread-safe, write-once artifact storage.
pub trait ArtifactStore: Send + Sync {
    /// Publishes an artifact atomically.
    ///
    /// Succeeds if identical content is already stored, and fails with
    /// [`io::ErrorKind::AlreadyExists`] if the stored content differs.
    fn put(&self, id: Uuid, kind: Artifact, bytes: &[u8]) -> io::Result<()>;

    /// Returns the stored bytes, or [`io::ErrorKind::NotFound`] if absent.
    fn get(&self, id: Uuid, kind: Artifact) -> io::Result<Vec<u8>>;
}

/// Artifact store backed by a single local directory.
///
/// The root must be private to the application: other writers in it are
/// trusted. Filenames derive only from the id and kind, never from user input.
#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    /// Opens the store, creating `root` if needed.
    ///
    /// On Unix, newly created directories are accessible only by the owner.
    /// Permissions of an existing directory are left unchanged.
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref();
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(root)?;

        // An absolute path keeps the store valid if the working directory changes.
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    fn path(&self, id: Uuid, kind: Artifact) -> PathBuf {
        self.root
            .join(format!("{}.{}", id.hyphenated(), kind.suffix()))
    }

    /// Makes directory entries durable where the platform supports it.
    fn sync_root(&self) -> io::Result<()> {
        #[cfg(unix)]
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}

impl ArtifactStore for LocalStore {
    fn put(&self, id: Uuid, kind: Artifact, bytes: &[u8]) -> io::Result<()> {
        // The temporary file lives in the root so publishing stays within one
        // filesystem. It is removed on drop if it is not persisted.
        let mut file = Builder::new().prefix(".tmp-").tempfile_in(&self.root)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;

        if let Err(error) = file.persist_noclobber(self.path(id, kind)) {
            if error.error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error.error);
            }
            if self.get(id, kind)? != bytes {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{kind:?} for {id} already exists with different content"),
                ));
            }
        }

        // Replays sync too: the original writer may not have reached this point.
        self.sync_root()
    }

    fn get(&self, id: Uuid, kind: Artifact) -> io::Result<Vec<u8>> {
        fs::read(self.path(id, kind))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::thread;
    use tempfile::TempDir;

    const KINDS: [Artifact; 4] = [
        Artifact::DraftJson,
        Artifact::SignedXml,
        Artifact::SubmissionZip,
        Artifact::CdrZip,
    ];

    fn store() -> (TempDir, LocalStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::new(dir.path().join("artifacts")).unwrap();
        (dir, store)
    }

    fn file_count(store: &LocalStore) -> usize {
        fs::read_dir(&store.root).unwrap().count()
    }

    #[test]
    fn roundtrips_bytes_and_survives_reopening() {
        let (_dir, store) = store();
        let id = Uuid::new_v4();
        let binary: Vec<u8> = (0..=255).collect();
        store.put(id, Artifact::CdrZip, &binary).unwrap();
        store.put(id, Artifact::DraftJson, b"").unwrap();

        let reopened = LocalStore::new(&store.root).unwrap();
        assert_eq!(reopened.get(id, Artifact::CdrZip).unwrap(), binary);
        assert_eq!(reopened.get(id, Artifact::DraftJson).unwrap(), b"");
    }

    #[test]
    fn isolates_ids_and_kinds() {
        let (_dir, store) = store();
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        for id in ids {
            for kind in KINDS {
                let content = format!("{id}-{kind:?}");
                store.put(id, kind, content.as_bytes()).unwrap();
            }
        }
        for id in ids {
            for kind in KINDS {
                let content = format!("{id}-{kind:?}");
                assert_eq!(store.get(id, kind).unwrap(), content.as_bytes());
            }
        }
    }

    #[test]
    fn isolates_roots() {
        let (_first_dir, first) = store();
        let (_second_dir, second) = store();
        let id = Uuid::new_v4();
        first.put(id, Artifact::SignedXml, b"first").unwrap();

        let error = second.get(id, Artifact::SignedXml).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn filenames_are_stable() {
        let names = KINDS.map(|kind| {
            let store = LocalStore {
                root: PathBuf::new(),
            };
            store.path(Uuid::nil(), kind)
        });
        let expected = ["draft.json", "signed.xml", "submission.zip", "cdr.zip"]
            .map(|suffix| PathBuf::from(format!("00000000-0000-0000-0000-000000000000.{suffix}")));
        assert_eq!(names, expected);
    }

    #[test]
    fn identical_replay_succeeds_and_conflict_preserves_original() {
        let (_dir, store) = store();
        let id = Uuid::new_v4();
        store.put(id, Artifact::SignedXml, b"original").unwrap();
        store.put(id, Artifact::SignedXml, b"original").unwrap();

        let error = store.put(id, Artifact::SignedXml, b"changed").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(store.get(id, Artifact::SignedXml).unwrap(), b"original");
        assert_eq!(file_count(&store), 1, "temporary files must be removed");
    }

    #[test]
    fn concurrent_identical_writes_all_succeed() {
        let (_dir, store) = store();
        let id = Uuid::new_v4();
        let bytes = vec![7; 64 * 1024];
        let barrier = Barrier::new(8);

        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    store.put(id, Artifact::SubmissionZip, &bytes).unwrap();
                    assert_eq!(store.get(id, Artifact::SubmissionZip).unwrap(), bytes);
                });
            }
        });
        assert_eq!(file_count(&store), 1);
    }

    #[test]
    fn concurrent_conflicting_writes_have_one_winner() {
        let (_dir, store) = store();
        let id = Uuid::new_v4();
        let barrier = Barrier::new(8);

        let results: Vec<(Vec<u8>, io::Result<()>)> = thread::scope(|scope| {
            let handles: Vec<_> = (0..8u8)
                .map(|value| {
                    let (store, barrier) = (&store, &barrier);
                    scope.spawn(move || {
                        let bytes = vec![value; 64 * 1024];
                        barrier.wait();
                        let result = store.put(id, Artifact::CdrZip, &bytes);
                        (bytes, result)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });

        let stored = store.get(id, Artifact::CdrZip).unwrap();
        let mut winners = 0;
        for (bytes, result) in results {
            match result {
                Ok(()) => {
                    winners += 1;
                    assert_eq!(bytes, stored);
                }
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
            }
        }
        assert_eq!(winners, 1);
        assert_eq!(file_count(&store), 1);
    }

    #[cfg(unix)]
    #[test]
    fn created_root_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, store) = store();
        let id = Uuid::new_v4();
        store.put(id, Artifact::DraftJson, b"{}").unwrap();

        for path in [store.root.clone(), store.path(id, Artifact::DraftJson)] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
    }
}
