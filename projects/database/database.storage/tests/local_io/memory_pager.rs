use database_formats::yy::yydb::{PAGE_SIZE, encode_empty_page0};
use database_storage::local_io::MemoryPager;
use database_types::Error;

#[test]
fn memory_pager_bootstrap_page0() {
    let id = [0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x00, 0x80, 0, 0, 0, 0, 1];
    let pager = MemoryPager::new_empty(id, 0x01);
    assert_eq!(pager.page_count(), 1);
    let header = pager.header().unwrap();
    assert_eq!(header.slot.database_id, id);

    let golden = encode_empty_page0(id, 0x01);
    assert_eq!(golden.len(), PAGE_SIZE);
    let page0 = pager.get_page(0).unwrap().unwrap();
    assert_eq!(page0, golden);
}

#[test]
fn memory_pager_refuses_resident_page_over_budget() {
    let id = [0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x00, 0x80, 0, 0, 0, 0, 1];
    let mut pager = MemoryPager::new_empty(id, 0x01);
    pager.set_memory_limit(2 * PAGE_SIZE as u64);
    pager.put_page(1, vec![0x11; PAGE_SIZE]).unwrap();
    assert_eq!(pager.memory_usage(), 2 * PAGE_SIZE);

    let error = pager.put_page(2, vec![0x22; PAGE_SIZE]).expect_err("third resident page exceeds the budget");
    assert!(matches!(error, Error::MemoryBudgetExceeded { limit_bytes, .. } if limit_bytes == 2 * PAGE_SIZE as u64));
    assert_eq!(pager.memory_usage(), 2 * PAGE_SIZE);
    assert!(pager.get_page(2).unwrap().is_none());
}
