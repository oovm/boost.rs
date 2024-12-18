//! Consistency probes and orphan-object reclamation (§17.6 storage wrap-up).
//!
//! Reclamation is snapshot-safe: the reference closure is the union over the
//! current committed image **and every image a live handle pins** — read
//! views and open write-transaction bases, read atomically from the existing
//! [`read_views`](super::Connection::read_views) registry. A pinned view
//! resolves its oversized payloads lazily from the content-addressed blob
//! tree (the one post-pin disk path established by the physical read-view
//! invariant in [`super::state`]), so a blob that only a pinned image still
//! names must not be reclaimed under it.
//!
//! The closure has one more tier: **in-flight object writes** (§17.6 B2). A
//! payload written through `put_chunk` exists before the row referencing it
//! commits, so no image can name it yet. The object store's in-flight
//! registry is the write-side counterpart of the snapshot-pin registry and
//! the same reclaim authority consumes both: a registration is promoted when
//! a sweep observes a live image referencing the hash (from then on the image
//! closure alone protects it), retired by an explicit host release, bounded
//! by a window backstop for unreleased abandons, and dropped with the store.
//!
//! The race window is closed by the publish lock, not by ordering tricks:
//! `reclaim_orphans` holds `commit_lock` across the whole collect-and-delete
//! step, and a publish is the only thing that can move the root image, so the
//! scanned union cannot go stale mid-sweep. A view or transaction created
//! after the union was taken pins `current_image()` — the very root the scan
//! read — never an older image, so its references are already inside the
//! scanned set. Handles releasing their pins concurrently only shrink the
//! live set, which is conservative: the sweep keeps a blob a just-dropped
//! snapshot referenced, and the next sweep collects it. The in-flight check
//! and the deletes share one store lock inside the sweep, and `put_chunk`
//! registers before its payload becomes visible, so a write is either
//! protected or was never listed.

use std::collections::HashSet;

use crate::engine::{DoctorReport, ObjectRef, ReclaimReport, Result, objects::references as refs, storage::doctor};

use super::Connection;

impl Connection {
    /// The live-snapshot reference closure: hashes reachable from the current
    /// committed image plus every image a live handle pins, under
    /// `namespace_prefix`.
    ///
    /// Both the orphan listing and the reclaim decision run on this set
    /// unioned with the store's in-flight registrations, so "orphan" means
    /// *unreferenced by every live snapshot and not a staged write*, not
    /// merely unreferenced by the newest one. Each image is scanned under its
    /// own resolved contract: a field-id-keyed row needs the schema directory
    /// of the generation that wrote it, which the image itself carries.
    ///
    /// A file-backed read view carries no whole-image mirror (§17.3): its live
    /// snapshot is the pinned page-view generation, so the closure resolves
    /// that generation's rows through the handle here. The scan materializes
    /// the generation only for the sweep — a rare maintenance path running
    /// under the publish lock — never for ordinary view reads.
    pub(crate) fn live_object_references(&self, namespace_prefix: &str) -> Result<HashSet<[u8; 32]>> {
        let mut referenced = HashSet::new();
        let mut images: Vec<std::sync::Arc<super::State>> = Vec::new();
        for (image, page_view) in self.live_snapshot_pins() {
            match page_view {
                Some(view) => images.push(std::sync::Arc::new(self.view_window_state(&view, &image, None)?)),
                None => images.push(image),
            }
        }
        images.push(std::sync::Arc::new(self.read_state()?));
        for image in &images {
            let hashes = match image.resolved_contract.as_ref() {
                Some(contract) => self.with_row_context(contract, || refs::referenced_hashes(&image.records, namespace_prefix, &self.objects))?,
                None => refs::referenced_hashes(&image.records, namespace_prefix, &self.objects)?,
            };
            referenced.extend(hashes);
        }
        Ok(referenced)
    }

    /// List CAS objects under `namespace_prefix` that no live snapshot
    /// references and that carry no in-flight write registration.
    pub fn scan_orphans(&self, namespace_prefix: &str) -> Result<Vec<ObjectRef>> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let referenced = self.live_object_references(namespace_prefix)?;
        Ok(self.objects.orphans_excluding_inflight(self.objects.list_objects()?, &referenced))
    }

    /// Run read-only consistency probes against this database.
    pub fn doctor(&self) -> Result<DoctorReport> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let state = self.read_state()?;
        let mut report = doctor::diagnose(&state.records, &self.objects, self.path(), self.wal_bytes())?;
        if let Some(path) = self.path() {
            report.issues.extend(database_storage::local::diagnose_file(path)?);
        }
        Ok(report)
    }

    /// Delete objects that are still unreferenced after a fresh live-snapshot
    /// scan, including blobs pinned only by a live read view or transaction
    /// and blobs whose row has not committed yet (in-flight registrations).
    pub fn reclaim_orphans(&self, objects: &[ObjectRef]) -> Result<ReclaimReport> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let referenced = self.live_object_references("")?;
        let mut report = ReclaimReport::default();
        report.reclaimed_objects = self.objects.reclaim_unreferenced(objects, &referenced)?;
        Ok(report)
    }
}
