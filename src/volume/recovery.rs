//! Gives back the volumes of sandboxes that a stopped server took with it.
//!
//! A running sandbox is not recorded on disk, so after a crash its volume stays
//! reserved by an owner nobody knows, and what the guest wrote since the last
//! capture exists only in the overlaybd upper of the sandbox's work directory.
//! Recovery seals that upper into the volume, publishes it and only then
//! releases the reservation. Whenever the files do not add up it leaves the
//! volume reserved and every file in place: an unavailable volume can be
//! repaired, lost writes cannot.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{bail, ensure, Context, Result};
use overlaybd::backend::local::LocalFile;
use overlaybd::config::{load_image_config, ImageConfig, LayerConfig, UpperConfig, UpperMode};
use overlaybd::index_file::{open_file_ro, open_file_rw};
use overlaybd::virtual_file::VirtualFile;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::{VolumeManager, VolumeMode, VolumeStatus, DEFAULT_VOLUME_PAGE_SIZE};
use crate::types::extra_drive_runtime_dir;

const IMAGE_CONFIG_FILE: &str = "image.json";

struct LostVolume {
    id: String,
    owner: String,
    /// Live overlaybd directories of this volume in the previous run.
    runtime_dirs: Vec<PathBuf>,
}

pub struct VolumeRecovery {
    manager: Arc<VolumeManager>,
    lost: Vec<LostVolume>,
    work_dirs: Vec<PathBuf>,
}

impl VolumeRecovery {
    /// Finds the exclusive volumes whose owner is not in `live_owners`.
    ///
    /// Call this before the server accepts requests. `work_dirs` are the
    /// sandbox work directories of the previous run. With `only_node` false,
    /// other nodes share the catalog, so an unknown owner may be alive
    /// elsewhere and only volumes with files in `work_dirs` are taken back.
    pub async fn plan(
        manager: Arc<VolumeManager>,
        live_owners: HashSet<String>,
        work_dirs: Vec<PathBuf>,
        only_node: bool,
    ) -> Result<Self> {
        let mut lost = Vec::new();
        let mut next_token = None;
        loop {
            let page = manager
                .list_page(next_token.as_deref(), DEFAULT_VOLUME_PAGE_SIZE)
                .await
                .context("list volumes to recover")?;
            for record in page.records {
                let Some(owner) = record.reserved_by_sandbox_id else {
                    continue;
                };
                if record.mode != VolumeMode::Exclusive || live_owners.contains(&owner) {
                    continue;
                }
                let runtime_dirs = work_dirs
                    .iter()
                    .map(|work_dir| extra_drive_runtime_dir(work_dir, &record.id))
                    .filter(|dir| dir.join(IMAGE_CONFIG_FILE).exists())
                    .collect::<Vec<_>>();
                if only_node || !runtime_dirs.is_empty() {
                    lost.push(LostVolume {
                        id: record.id,
                        owner,
                        runtime_dirs,
                    });
                }
            }
            next_token = page.next_token;
            if next_token.is_none() {
                break;
            }
        }
        Ok(Self {
            manager,
            lost,
            work_dirs,
        })
    }

    /// Tries every volume that is still lost. Returns true once none is left;
    /// until then it can be called again.
    pub async fn run(&mut self) -> bool {
        let mut still_lost = Vec::new();
        for volume in std::mem::take(&mut self.lost) {
            match self.manager.recover_lost_volume(&volume).await {
                Ok(()) => info!(
                    volume_id = %volume.id,
                    lost_sandbox_id = %volume.owner,
                    "volume of a lost sandbox recovered"
                ),
                Err(error) => {
                    error!(
                        volume_id = %volume.id,
                        lost_sandbox_id = %volume.owner,
                        runtime_dirs = ?volume.runtime_dirs,
                        error = %format_args!("{error:#}"),
                        "volume of a lost sandbox not recovered; its files are kept"
                    );
                    still_lost.push(volume);
                }
            }
        }
        self.lost = still_lost;
        self.remove_finished_work_dirs().await;
        self.lost.is_empty()
    }

    async fn remove_finished_work_dirs(&mut self) {
        let lost = &self.lost;
        let (keep, finished) = std::mem::take(&mut self.work_dirs)
            .into_iter()
            .partition::<Vec<_>, _>(|work_dir| {
                lost.iter()
                    .flat_map(|volume| &volume.runtime_dirs)
                    .any(|dir| dir.starts_with(work_dir))
            });
        self.work_dirs = keep;
        for work_dir in finished {
            if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
                warn!(path = %work_dir.display(), %error, "failed to remove a leftover sandbox work directory");
            }
        }
    }
}

impl VolumeManager {
    async fn recover_lost_volume(&self, volume: &LostVolume) -> Result<()> {
        let record = self.get(&volume.id).await?;
        if record.reserved_by_sandbox_id.as_deref() != Some(&volume.owner) {
            return Ok(());
        }
        let data_dir = self.data_dir(&volume.id);
        let saved_path = data_dir.join(IMAGE_CONFIG_FILE);
        let saved = saved_path
            .exists()
            .then(|| load_image_config(&saved_path))
            .transpose()?;

        let layers = match newest_runtime(&volume.runtime_dirs, saved.as_ref())? {
            Some(runtime_path) => {
                let image = seal_runtime(&runtime_path, &data_dir).await?;
                ensure!(
                    image.lowers.len() >= record.backing_layers.len(),
                    "the previous run's files are older than the published volume"
                );
                write_image_config(&saved_path, &image)?;
                image.lowers.len()
            }
            None => saved.map_or(0, |image| image.lowers.len()),
        };

        let owned = std::slice::from_ref(&volume.id);
        if layers > 0 && layers >= record.backing_layers.len() {
            self.recover_and_publish_backings(&volume.owner, owned)
                .await?;
        } else {
            // This disk holds nothing newer than the repository's copy.
            ensure!(
                record.status == VolumeStatus::Ready && !record.backing_layers.is_empty(),
                "neither local files nor a complete published copy exist"
            );
        }
        self.replace_owner_for(&volume.owner, None, owned).await?;
        Ok(())
    }
}

/// Picks the runtime config that continues `saved`, the volume's last capture.
fn newest_runtime(
    runtime_dirs: &[PathBuf],
    saved: Option<&ImageConfig>,
) -> Result<Option<PathBuf>> {
    let saved = saved.map(layer_keys).unwrap_or_default();
    let mut newest: Option<((usize, SystemTime), PathBuf)> = None;
    for dir in runtime_dirs {
        let path = dir.join(IMAGE_CONFIG_FILE);
        let layers = layer_keys(&load_image_config(&path)?);
        if layers.len() < saved.len() && saved.starts_with(&layers) {
            // An older run of this volume, already captured.
            continue;
        }
        ensure!(
            layers.starts_with(&saved),
            "{} does not continue the volume's last capture",
            path.display()
        );
        let rank = (layers.len(), fs::metadata(&path)?.modified()?);
        if newest.as_ref().is_none_or(|(best, _)| rank > *best) {
            newest = Some((rank, path));
        }
    }
    Ok(newest.map(|(_, path)| path))
}

fn layer_keys(image: &ImageConfig) -> Vec<PathBuf> {
    image
        .lowers
        .iter()
        .map(|layer| {
            if layer.file.is_empty() {
                PathBuf::from(&layer.digest)
            } else {
                fs::canonicalize(&layer.file).unwrap_or_else(|_| PathBuf::from(&layer.file))
            }
        })
        .collect()
}

/// Turns the runtime's writes into sealed layers in `data_dir` and returns the
/// resulting read-only image. The runtime config is updated after each step, so
/// a crash in between continues where it stopped.
async fn seal_runtime(runtime_path: &Path, data_dir: &Path) -> Result<ImageConfig> {
    let mut image = load_image_config(runtime_path)?;
    if let Some(layer) = unrecorded_layer(runtime_path, &image, data_dir)? {
        push_layer(&mut image, &layer);
        write_image_config(runtime_path, &image)?;
    }
    if !image.upper.data.is_empty() && Path::new(&image.upper.data).exists() {
        let layer = data_dir.join(format!("snapshot-{}.commit", Uuid::now_v7().simple()));
        seal_upper(&image.upper, &layer)
            .await
            .with_context(|| format!("seal {}", image.upper.data))?;
        push_layer(&mut image, &layer);
    }
    image.upper = UpperConfig::default();
    write_image_config(runtime_path, &image)?;
    image.result_file = "./result.txt".to_owned();
    Ok(image)
}

/// A capture, or an earlier recovery, moves the sealed layer into `data_dir`
/// before it adds it to the runtime config. Stopping in between leaves a layer
/// that is newer than the config and that the config does not name; ignoring it
/// would drop its writes.
fn unrecorded_layer(
    runtime_path: &Path,
    image: &ImageConfig,
    data_dir: &Path,
) -> Result<Option<PathBuf>> {
    let recorded = layer_keys(image);
    let config_written = fs::metadata(runtime_path)?.modified()?;
    let mut found = None;
    for entry in fs::read_dir(data_dir).with_context(|| format!("list {}", data_dir.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        let is_snapshot = name
            .to_str()
            .is_some_and(|name| name.starts_with("snapshot-") && name.ends_with(".commit"));
        if !is_snapshot || entry.metadata()?.modified()? < config_written {
            continue;
        }
        let path = fs::canonicalize(entry.path())?;
        if recorded.contains(&path) {
            continue;
        }
        if found.replace(path).is_some() {
            bail!(
                "several sealed layers in {} are unaccounted for",
                data_dir.display()
            );
        }
    }
    Ok(found)
}

fn push_layer(image: &mut ImageConfig, layer: &Path) {
    image.lowers.push(LayerConfig {
        file: layer.to_string_lossy().into_owned(),
        ..LayerConfig::default()
    });
}

async fn seal_upper(upper: &UpperConfig, output: &Path) -> Result<()> {
    let open = |path: &str| -> Result<Arc<dyn VirtualFile>> {
        Ok(Arc::new(LocalFile::open_rw(path, false)?))
    };
    // Already sealed when the previous run stopped between sealing and moving.
    if open_file_ro(open(&upper.data)?).await.is_err() {
        let index = match upper.writable_mode() {
            UpperMode::Sparse => None,
            UpperMode::LogStructured | UpperMode::HybridLogStructured => Some(open(&upper.index)?),
        };
        open_file_rw(open(&upper.data)?, index)
            .await?
            .close_seal()
            .await?;
    }
    fs::File::open(&upper.data)?.sync_all()?;
    fs::rename(&upper.data, output)
        .with_context(|| format!("move the sealed layer to {}", output.display()))
}

fn write_image_config(path: &Path, image: &ImageConfig) -> Result<()> {
    let parent = path.parent().context("image config has no parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&serde_json::to_vec_pretty(image)?)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests;
