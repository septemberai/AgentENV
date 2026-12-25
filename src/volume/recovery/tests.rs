use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use overlaybd::index_file::{create_file_rw, open_files_ro, LSMTFile, LayerInfo, RwLayout};

use super::*;
use crate::snapshot::backends::{PosixFsBackend, PosixFsBackendConfig};
use crate::volume::VolumeError;

const SIZE_MB: u64 = 1;
const BLOCK: usize = 4096;
const LOST: &str = "lost-sandbox";

/// One engine host: its volumes on disk and one running sandbox's work directory.
struct Host {
    root: tempfile::TempDir,
    manager: Arc<VolumeManager>,
    volume_id: String,
}

impl Host {
    /// A published volume whose block 0 is `a`, mounted by `LOST`.
    async fn with_mounted_volume() -> Self {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("base.commit");
        let upper = root.path().join("base-upper");
        fs::create_dir(&upper).unwrap();
        write_block(&new_upper(&upper).await, 0, b'a').await;
        seal_upper(&upper_config(&upper), &base).await.unwrap();
        let source = root.path().join("source.json");
        let mut image = ImageConfig::default();
        push_layer(&mut image, &base);
        write_image_config(&source, &image).unwrap();

        let manager = manager_at(root.path()).await;
        let volume = manager
            .create(
                "engine-data".to_owned(),
                VolumeMode::Exclusive,
                None,
                Some(source),
                SIZE_MB,
            )
            .await
            .unwrap();
        manager.reserve(&volume.id, LOST).await.unwrap();
        Self {
            root,
            manager,
            volume_id: volume.id,
        }
    }

    fn work_dir(&self, name: &str) -> PathBuf {
        self.root.path().join("firecracker-work").join(name)
    }

    fn saved_image(&self) -> PathBuf {
        self.manager.data_dir(&self.volume_id).join("image.json")
    }

    /// Mounts the volume's current image the way the ublk daemon does.
    async fn mount(&self, work_dir: &str) -> (PathBuf, LSMTFile) {
        let dir = extra_drive_runtime_dir(&self.work_dir(work_dir), &self.volume_id);
        fs::create_dir_all(&dir).unwrap();
        let upper = new_upper(&dir).await;
        let mut image = load_image_config(self.saved_image()).unwrap();
        image.upper = upper_config(&dir);
        write_image_config(&dir.join("image.json"), &image).unwrap();
        (dir, upper)
    }

    /// Starts the server again, on the same disk, and recovers.
    async fn restart(&mut self, live: &[&str], only_node: bool) -> (VolumeRecovery, bool) {
        self.manager = manager_at(self.root.path()).await;
        let work_dirs = fs::read_dir(self.root.path().join("firecracker-work"))
            .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
            .unwrap_or_default();
        let mut recovery = VolumeRecovery::plan(
            Arc::clone(&self.manager),
            live.iter().map(|owner| owner.to_string()).collect(),
            work_dirs,
            only_node,
        )
        .await
        .unwrap();
        let done = recovery.run().await;
        (recovery, done)
    }

    async fn owner(&self) -> Option<String> {
        self.manager
            .get(&self.volume_id)
            .await
            .unwrap()
            .reserved_by_sandbox_id
    }

    /// Mounts the volume for a new sandbox on a host with an empty disk, so the
    /// blocks come from the repository alone.
    async fn published_blocks(&self, count: usize) -> Vec<u8> {
        let elsewhere = tempfile::tempdir().unwrap();
        let backend = PosixFsBackend::new(PosixFsBackendConfig {
            root: self.root.path().join("repository"),
            cache_root: Some(elsewhere.path().join("cache")),
            runtime_cache_root: Some(elsewhere.path().join("runtime")),
        })
        .unwrap();
        let manager = VolumeManager::open_with_repository(
            elsewhere.path().join("volumes/catalog"),
            backend.repository(),
        )
        .await
        .unwrap();
        manager
            .reserve(&self.volume_id, "new-sandbox")
            .await
            .unwrap();
        let record = manager.materialize_backing(&self.volume_id).await.unwrap();
        let image = load_image_config(record.backing_image_config.unwrap()).unwrap();
        let layers = image
            .lowers
            .iter()
            .map(|layer| Arc::new(LocalFile::open_ro(&layer.file).unwrap()) as Arc<dyn VirtualFile>)
            .collect::<Vec<_>>();
        let disk = open_files_ro(&layers).await.unwrap();
        let mut blocks = Vec::new();
        for block in 0..count {
            blocks.push(disk.read_at((block * BLOCK) as u64, BLOCK).await.unwrap()[0]);
        }
        blocks
    }
}

async fn manager_at(root: &Path) -> Arc<VolumeManager> {
    let backend = PosixFsBackend::new(PosixFsBackendConfig {
        root: root.join("repository"),
        cache_root: Some(root.join("cache")),
        runtime_cache_root: Some(root.join("runtime")),
    })
    .unwrap();
    Arc::new(
        VolumeManager::open_with_repository(root.join("volumes/catalog"), backend.repository())
            .await
            .unwrap(),
    )
}

fn upper_config(dir: &Path) -> UpperConfig {
    UpperConfig {
        mode: Some(UpperMode::HybridLogStructured),
        data: dir.join("upper.data").to_string_lossy().into_owned(),
        index: dir.join("upper.index").to_string_lossy().into_owned(),
        ..UpperConfig::default()
    }
}

async fn new_upper(dir: &Path) -> LSMTFile {
    let open = |name: &str| -> Arc<dyn VirtualFile> {
        Arc::new(LocalFile::open_rw(dir.join(name), true).unwrap())
    };
    let mut layer = LayerInfo::new(
        open("upper.data"),
        Some(open("upper.index")),
        SIZE_MB * 1024 * 1024,
    );
    layer.rw_layout = RwLayout::HybridLogStructured;
    create_file_rw(layer).await.unwrap()
}

async fn write_block(disk: &LSMTFile, block: usize, byte: u8) {
    disk.write_at((block * BLOCK) as u64, &vec![byte; BLOCK])
        .await
        .unwrap();
}

#[tokio::test]
async fn a_new_sandbox_gets_everything_the_lost_one_wrote() {
    let mut host = Host::with_mounted_volume().await;
    let (_, disk) = host.mount("agentenv-fc-1").await;
    write_block(&disk, 1, b'b').await;
    write_block(&disk, 0, b'c').await;
    drop(disk);
    assert_eq!(
        host.manager.reserve(&host.volume_id, "new-sandbox").await,
        Err(VolumeError::Reserved(LOST.to_owned()))
    );

    let (_, done) = host.restart(&[], true).await;

    assert!(done);
    assert_eq!(host.owner().await, None);
    assert!(!host.work_dir("agentenv-fc-1").exists());
    assert_eq!(host.published_blocks(3).await, [b'c', b'b', 0]);
}

#[tokio::test]
async fn a_volume_survives_one_crash_after_another() {
    let mut host = Host::with_mounted_volume().await;
    for (block, byte) in [(1, b'b'), (2, b'c'), (3, b'd')] {
        let (_, disk) = host.mount(&format!("agentenv-fc-{block}")).await;
        write_block(&disk, block, byte).await;
        drop(disk);
        assert!(host.restart(&[], true).await.1);
        host.manager.reserve(&host.volume_id, LOST).await.unwrap();
        host.manager
            .materialize_backing(&host.volume_id)
            .await
            .unwrap();
    }
    assert!(host.restart(&[], true).await.1);
    assert_eq!(host.published_blocks(4).await, [b'a', b'b', b'c', b'd']);
}

#[tokio::test]
async fn a_crash_between_sealing_and_recording_a_capture_loses_neither_side() {
    let mut host = Host::with_mounted_volume().await;
    let (dir, disk) = host.mount("agentenv-fc-1").await;
    write_block(&disk, 1, b'b').await;
    write_block(&disk, 2, b'b').await;
    drop(disk);
    let sealed = host
        .manager
        .data_dir(&host.volume_id)
        .join("snapshot-1.commit");
    seal_upper(&upper_config(&dir), &sealed).await.unwrap();
    fs::remove_file(dir.join("upper.index")).unwrap();
    let disk = new_upper(&dir).await;
    write_block(&disk, 2, b'c').await;
    drop(disk);

    assert!(host.restart(&[], true).await.1);

    assert_eq!(host.published_blocks(3).await, [b'a', b'b', b'c']);
}

#[tokio::test]
async fn a_recovery_that_was_itself_interrupted_continues() {
    for moved in [false, true] {
        let mut host = Host::with_mounted_volume().await;
        let (dir, disk) = host.mount("agentenv-fc-1").await;
        write_block(&disk, 1, b'b').await;
        disk.close_seal().await.unwrap();
        drop(disk);
        if moved {
            let data_dir = host.manager.data_dir(&host.volume_id);
            fs::rename(dir.join("upper.data"), data_dir.join("snapshot-1.commit")).unwrap();
        }

        assert!(host.restart(&[], true).await.1);

        assert_eq!(
            host.published_blocks(2).await,
            [b'a', b'b'],
            "moved: {moved}"
        );
    }
}

#[tokio::test]
async fn unreadable_writes_keep_the_volume_reserved_until_they_can_be_read() {
    let mut host = Host::with_mounted_volume().await;
    let (dir, disk) = host.mount("agentenv-fc-1").await;
    write_block(&disk, 1, b'b').await;
    drop(disk);
    let index = dir.join("upper.index");
    let intact = fs::read(&index).unwrap();
    fs::write(&index, &intact[..intact.len() - 1]).unwrap();

    let (mut recovery, done) = host.restart(&[], true).await;

    assert!(!done);
    assert_eq!(host.owner().await.as_deref(), Some(LOST));
    assert!(dir.join("upper.data").exists());

    fs::write(&index, &intact).unwrap();
    assert!(recovery.run().await);
    assert_eq!(host.owner().await, None);
    assert_eq!(host.published_blocks(2).await, [b'a', b'b']);
}

#[tokio::test]
async fn a_lost_disk_falls_back_to_the_published_volume() {
    let mut host = Host::with_mounted_volume().await;
    fs::remove_dir_all(host.manager.data_dir(&host.volume_id)).unwrap();

    assert!(host.restart(&[], true).await.1);

    assert_eq!(host.owner().await, None);
    assert_eq!(host.published_blocks(1).await, [b'a']);
}

#[tokio::test]
async fn an_older_disk_never_replaces_newer_published_writes() {
    let mut host = Host::with_mounted_volume().await;
    let old_image = fs::read(host.saved_image()).unwrap();
    let (_, disk) = host.mount("agentenv-fc-1").await;
    write_block(&disk, 1, b'b').await;
    drop(disk);
    assert!(host.restart(&[], true).await.1);
    host.manager.reserve(&host.volume_id, LOST).await.unwrap();
    fs::write(host.saved_image(), old_image).unwrap();

    assert!(host.restart(&[], true).await.1);

    assert_eq!(host.published_blocks(2).await, [b'a', b'b']);
}

#[tokio::test]
async fn volumes_of_paused_sandboxes_are_left_alone() {
    let mut host = Host::with_mounted_volume().await;

    assert!(host.restart(&[LOST], true).await.1);

    assert_eq!(host.owner().await.as_deref(), Some(LOST));
}

#[tokio::test]
async fn a_shared_catalog_only_gives_back_volumes_this_node_was_running() {
    let mut host = Host::with_mounted_volume().await;
    assert!(host.restart(&[], false).await.1);
    assert_eq!(host.owner().await.as_deref(), Some(LOST));

    let (_, disk) = host.mount("agentenv-fc-1").await;
    write_block(&disk, 1, b'b').await;
    drop(disk);
    assert!(host.restart(&[], false).await.1);
    assert_eq!(host.owner().await, None);
    assert_eq!(host.published_blocks(2).await, [b'a', b'b']);
}
