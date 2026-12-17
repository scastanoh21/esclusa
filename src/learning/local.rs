//! Small per-project series. Only digests and closed workload names reach SQL.
use super::{Sample, Work};
use crate::database::{err, hex};
use rusqlite::{Connection, params};
use std::io;

fn label(work: Work) -> io::Result<String> {
    serde_json::from_value(serde_json::to_value(work)?).map_err(Into::into)
}
pub(super) fn rows(c: &Connection, id: [u8; 32], work: Work) -> io::Result<Vec<Sample>> {
    let mut q = c
        .prepare("SELECT data FROM samples WHERE project=? AND work=? ORDER BY slot DESC LIMIT 33")
        .map_err(err)?;
    let mut series = Vec::new();
    for row in q
        .query_map(params![hex(id), label(work)?], |r| r.get::<_, String>(0))
        .map_err(err)?
    {
        series.push(serde_json::from_str(&row.map_err(err)?)?);
    }
    if series.len() > 32 {
        return Err(io::Error::other("invalid project sample count"));
    }
    series.reverse();
    Ok(series)
}
pub(super) fn record(c: &Connection, id: [u8; 32], work: Work, sample: Sample) -> io::Result<()> {
    let project = hex(id);
    let work = label(work)?;
    c.execute("INSERT OR REPLACE INTO projects VALUES(?,(SELECT coalesce(max(updated),0)+1 FROM projects))",[&project]).map_err(err)?;
    c.execute("INSERT INTO samples SELECT ?1,?2,coalesce(max(slot),0)+1,?3 FROM samples WHERE project=?1 AND work=?2",params![project,work,serde_json::to_string(&sample)?]).map_err(err)?;
    c.execute("DELETE FROM samples WHERE project=?1 AND work=?2 AND slot<=(SELECT max(slot)-32 FROM samples WHERE project=?1 AND work=?2)",params![project,work]).map_err(err)?;
    c.execute("INSERT OR REPLACE INTO profiles SELECT ?1,?2,json_object('samples',count(*)) FROM samples WHERE project=?1 AND work=?2",params![project,work]).map_err(err)?;
    if c.execute("DELETE FROM projects WHERE project IN (SELECT project FROM projects ORDER BY updated DESC LIMIT -1 OFFSET 64)",[]).map_err(err)?!=0{
        c.execute_batch("DELETE FROM samples WHERE project<>'' AND project NOT IN (SELECT project FROM projects);
                         DELETE FROM profiles WHERE project<>'' AND project NOT IN (SELECT project FROM projects);").map_err(err)?;
    }
    Ok(())
}
pub(super) fn clear(c: &Connection) -> io::Result<()> {
    c.execute_batch("DELETE FROM projects; DELETE FROM samples WHERE project<>''; DELETE FROM profiles WHERE project<>'';
    UPDATE jobs SET project=NULL,work=NULL WHERE project IS NOT NULL OR work IS NOT NULL;").map_err(err)
}
