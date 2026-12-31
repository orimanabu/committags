use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior};

#[derive(clap::Subcommand)]
pub enum Cache {
    /// Report storage usage and snapshot counts
    Stats,
    /// Retain recently used snapshots and their required bases
    Gc {
        #[arg(long, default_value_t = 10)]
        keep: u32,
        #[arg(long)]
        dry_run: bool,
    },
}

pub fn run(
    db: &mut Connection,
    action: Cache,
    options: Option<crate::blocks::Options>,
) -> Result<()> {
    if let Cache::Gc { keep, dry_run } = action {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TEMP TABLE retained(id INTEGER PRIMARY KEY);")?;
        tx.execute("INSERT INTO retained SELECT s.id FROM snapshots s LEFT JOIN visits v ON s.id=v.snapshot
          ORDER BY v.sequence DESC,s.id DESC LIMIT ?",[keep])?;
        tx.execute_batch(
            "INSERT OR IGNORE INTO retained SELECT base FROM deltas WHERE snapshot IN retained;",
        )?;
        let removed: i64 = tx.query_row(
            "SELECT count(*) FROM snapshots WHERE id NOT IN retained",
            [],
            |r| r.get(0),
        )?;
        println!("dry_run={dry_run} remove_snapshots={removed}");
        if !dry_run {
            tx.execute_batch(include_str!("gc.sql"))?;
            crate::deferred::dictionary::gc(&tx)?;
            if let Some(opt) = options {
                crate::blocks::gc(&tx, opt.level)?;
            }
            tx.commit()?;
            db.execute_batch("VACUUM")?;
        }
    }
    let (full, delta, blobs, bytes): (i64, i64, i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM snapshots)-(SELECT count(*) FROM deltas),
         (SELECT count(*) FROM deltas),(SELECT count(*) FROM blobs),
         page_count*page_size FROM pragma_page_count,pragma_page_size",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mmap: i64 = db.query_row("PRAGMA mmap_size", [], |r| r.get(0))?;
    println!("full={full} delta={delta} blobs={blobs} bytes={bytes} mmap_limit={mmap}");
    Ok(())
}
