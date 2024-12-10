use crate::engine::{CompactReport, Error, Result};

use super::{Connection, is_yydx_main_path};

impl Connection {
    /// Fold WAL into the main file and reclaim safe orphan blobs on `.yydx` layouts.
    ///
    /// v0 compaction is checkpoint plus orphan GC. Catalog-referenced,
    /// live-snapshot-referenced (pinned read views and open transaction bases)
    /// and pinned chunks are preserved (Living `07` §8, §17.6 storage wrap-up).
    /// The whole collect-and-delete step runs under the publish lock, so no
    /// snapshot that starts after the scan can reference a deleted blob: it
    /// pins the same root image the scan already covered.
    pub fn compact_yydx(&self) -> Result<CompactReport> {
        let path = self.path().ok_or(Error::Unsupported("compact_yydx requires a file-backed connection"))?;
        if !is_yydx_main_path(path) {
            return Err(Error::Unsupported("compact_yydx requires a .yydx main file path"));
        }
        self.checkpoint()?;
        let orphans = self.scan_orphans("")?;
        let reclaim = self.reclaim_orphans(&orphans)?;
        Ok(CompactReport { checkpointed: true, orphans_reclaimed: reclaim.reclaimed_objects })
    }
}
