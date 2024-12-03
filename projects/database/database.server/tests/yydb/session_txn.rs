//! §17.2 排他使用约束：会话事务槽的 BEGIN / COMMIT / ROLLBACK 语义。
//!
//! 事务槽是会话私有资源：同一会话并发 BEGIN 必须明确报错而不是静默共享；
//! 无活动事务的 COMMIT / ROLLBACK / 保存点命令必须明确报错；提交或回滚后
//! 槽位释放，可再次 BEGIN。

use std::{
    sync::{Arc, Barrier},
    thread,
};

use database_execution::engine::Connection;
use database_server::yydb::session::{EngineSession, ServeBackend};
use database_types::Error;

fn session() -> EngineSession {
    EngineSession::new(Connection::open_in_memory().unwrap())
}

fn message(error: &Error) -> String {
    match error {
        Error::Schema { message } => message.clone(),
        other => other.to_string(),
    }
}

#[test]
fn second_begin_reports_exclusive_use() {
    let backend = session();
    backend.begin().unwrap();
    let error = backend.begin().expect_err("a second BEGIN must not share the open transaction");
    assert!(message(&error).contains("already open"), "got {error}");
}

#[test]
fn txn_commands_without_transaction_report_error() {
    let backend = session();
    for outcome in [backend.commit(), backend.rollback(), backend.savepoint("s"), backend.release_savepoint("s")] {
        let error = outcome.expect_err("transaction commands need an open transaction");
        assert!(message(&error).contains("no open transaction"), "got {error}");
    }
}

#[test]
fn concurrent_begin_on_one_session_takes_exactly_one_slot() {
    let backend = Arc::new(session());
    let barrier = Arc::new(Barrier::new(2));
    let first = {
        let backend = Arc::clone(&backend);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            backend.begin()
        })
    };
    let second = {
        let backend = Arc::clone(&backend);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            backend.begin()
        })
    };
    let outcomes = [first.join().unwrap(), second.join().unwrap()];
    let winners = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(winners, 1, "exactly one concurrent BEGIN may take the session slot");
    let loser = outcomes.iter().find(|outcome| outcome.is_err()).unwrap().as_ref().err().unwrap();
    assert!(message(loser).contains("already open"), "the loser gets an explicit error, got {loser}");
}

#[test]
fn slot_is_reusable_after_commit_and_rollback() {
    let backend = session();
    backend.begin().unwrap();
    backend.commit().unwrap();
    backend.begin().unwrap();
    backend.rollback().unwrap();

    // close 丢弃未提交事务后槽位同样可再用。
    backend.begin().unwrap();
    backend.close().unwrap();
    backend.begin().unwrap();
    backend.rollback().unwrap();
}
