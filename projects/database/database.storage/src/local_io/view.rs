//! Read-only page view handle .
//!
//! A `PageView` pins one committed publication generation of the pager: the
//! base file content it saw, the WAL visibility upper bound that generation
//! carries (a publish either lands its whole frame group or none of it, so a
//! generation *is* a WAL prefix), and the page-number version index the pager
//! keeps while the view lives. Point reads and range walks resolve every page
//! through the view's generation, so a pinned reader keeps reading the image it
//! pinned across later commits and across checkpoints that overwrite the main
//! file — no whole-database materialization, no in-place page mutation.
//!
//! Retention is bounded by the live views themselves: the pager records the
//! pre-image of a page only while at least one view could still name the
//! generation that image belonged to, and every successful publication prunes
//! what no live view can reach anymore. Releasing the last view drops the
//! version index entirely.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use database_formats::yy::yydb::header::{DatabaseHeader, parse_page0_checked};
use database_types::{Error, Result};

use crate::local_io::{
    memory::MemoryPager,
    pager::{DecodedPage, PageStore},
};

/// Registry of live view generations, shared between the pager and every
/// handle it hands out. A handle releases its generation on drop even if the
/// owner forgets, so retained versions are bounded by handles that are alive.
#[derive(Debug, Default)]
pub(crate) struct LiveViews {
    counts: Mutex<BTreeMap<u64, usize>>,
}

impl LiveViews {
    fn register(&self, generation: u64) {
        *self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(generation).or_insert(0) += 1;
    }

    fn release(&self, generation: u64) {
        let mut counts = self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = counts.get_mut(&generation) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&generation);
            }
        }
    }

    /// Oldest generation any live view can still name. `None` means no view
    /// depends on any old page image, so the version index can be dropped.
    pub(crate) fn oldest(&self) -> Option<u64> {
        self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).keys().next().copied()
    }

    /// Every generation a live view pins, ascending and deduplicated.
    pub(crate) fn generations(&self) -> Vec<u64> {
        self.counts.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).keys().copied().collect()
    }
}

/// A pinned read-only page view of one committed generation.
#[derive(Debug)]
pub struct PageView {
    generation: u64,
    live: Arc<LiveViews>,
}

impl PageView {
    /// Pin one generation and register it with the shared live-view registry.
    pub(crate) fn new(generation: u64, live: Arc<LiveViews>) -> Self {
        live.register(generation);
        Self { generation, live }
    }

    /// The generation this handle reads at.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for PageView {
    fn drop(&mut self) {
        self.live.release(self.generation);
    }
}

/// Page store that resolves every read through one pinned generation.
///
/// Reads consult the pager's version index for pages whose resident image is
/// newer than the pinned generation, and fall through to the resident map or
/// the main file for pages no later publication touched. The store is
/// read-only: the mutation half of [`PageStore`] reports `Unsupported`, so a
/// view can never be the vehicle of a write.
pub(crate) struct ViewStore<'a> {
    inner: &'a MemoryPager,
    generation: u64,
    decoded: RefCell<HashMap<u32, Arc<DecodedPage>>>,
    header: RefCell<Option<DatabaseHeader>>,
}

impl<'a> ViewStore<'a> {
    pub(crate) fn new(inner: &'a MemoryPager, view: &PageView) -> Self {
        Self { inner, generation: view.generation, decoded: RefCell::new(HashMap::new()), header: RefCell::new(None) }
    }
}

impl PageStore for ViewStore<'_> {
    fn header(&self) -> Result<DatabaseHeader> {
        if let Some(header) = self.header.borrow().as_ref() {
            return Ok(header.clone());
        }
        let page0 = self.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?;
        let header = parse_page0_checked(&page0)?;
        *self.header.borrow_mut() = Some(header.clone());
        Ok(header)
    }

    fn get_page(&self, page_id: u32) -> Result<Option<Vec<u8>>> {
        self.inner.page_at(page_id, self.generation)
    }

    fn put_page(&mut self, _page_id: u32, _image: Vec<u8>) -> Result<()> {
        Err(Error::Unsupported("page view is read-only"))
    }

    fn alloc_page_id(&mut self) -> Result<u32> {
        Err(Error::Unsupported("page view is read-only"))
    }

    fn set_record_root(&mut self, _page_id: u32) -> Result<()> {
        Err(Error::Unsupported("page view is read-only"))
    }

    fn decoded_page(&self, page_id: u32) -> Option<Arc<DecodedPage>> {
        self.decoded.borrow().get(&page_id).cloned()
    }

    fn store_decoded_page(&mut self, page_id: u32, page: Arc<DecodedPage>) {
        let mut decoded = self.decoded.borrow_mut();
        if decoded.len() >= 4_096 {
            decoded.clear();
        }
        decoded.insert(page_id, page);
    }

    fn ensure_working_pages(&self, pages: usize) -> Result<()> {
        self.inner.ensure_working_pages(pages)
    }

    fn ensure_working_bytes(&self, bytes: usize) -> Result<()> {
        self.inner.ensure_working_bytes(bytes)
    }
}
