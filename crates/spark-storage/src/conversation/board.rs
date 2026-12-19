//! Project board history is independent of chat revisions and read positions.
use super::{ReadTransaction, StateDatabase};
use crate::Result;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};
use spark_common::iso_now;

impl StateDatabase {
    pub fn create_board_topic(
        &self,
        project: &str,
        author: &str,
        subject: &str,
        message: &str,
    ) -> Result<i64> {
        self.write_connection(|db| {
            Ok(db.query_row(
                "INSERT INTO board_posts(project_path,author,created_at,subject,message)
                 VALUES (?1,?2,?3,?4,?5) RETURNING id",
                params![project, author, iso_now(), subject, message],
                |row| row.get(0),
            )?)
        })
    }

    pub fn reply_to_board_topic(
        &self,
        project: &str,
        topic: i64,
        author: &str,
        message: &str,
    ) -> Result<Option<i64>> {
        self.write_connection(|db| {
            // Check the project and reject replies to replies in the insert itself.
            Ok(db
                .query_row(
                    "INSERT INTO board_posts(project_path,topic_id,author,created_at,message)
                     SELECT project_path,id,?3,?4,?5 FROM board_posts
                     WHERE project_path=?1 AND id=?2 AND topic_id IS NULL RETURNING id",
                    params![project, topic, author, iso_now(), message],
                    |row| row.get(0),
                )
                .optional()?)
        })
    }
}

// IDs, unlike wall clock timestamps, order bursts of concurrent replies.
const SUMMARY: &str = "
    SELECT t.id,t.subject,t.author,t.created_at,latest.created_at,latest.id,
           (SELECT count(*) FROM board_posts WHERE project_path=t.project_path AND topic_id=t.id)
    FROM board_posts t JOIN board_posts latest ON latest.id=coalesce(
        (SELECT max(id) FROM board_posts WHERE project_path=t.project_path AND topic_id=t.id),t.id)
    WHERE t.project_path=?1 AND t.topic_id IS NULL";

fn summary(row: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, i64>(0)?, "subject": row.get::<_, String>(1)?,
        "author": row.get::<_, String>(2)?, "created_at": row.get::<_, String>(3)?,
        "updated_at": row.get::<_, String>(4)?, "last_id": row.get::<_, i64>(5)?,
        "reply_count": row.get::<_, i64>(6)?
    }))
}

impl ReadTransaction<'_> {
    pub fn board_topic_exists(&self, project: &str, id: i64) -> Result<bool> {
        Ok(self.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM board_posts WHERE project_path=?1 AND id=?2 AND topic_id IS NULL)",
            params![project, id],
            |row| row.get(0),
        )?)
    }

    pub fn board_topics(
        &self,
        project: &str,
        query: &str,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Value> {
        let mut stmt = self.connection().prepare(&format!(
            "{SUMMARY}
            AND latest.id < ?2 AND (?3='' OR instr(lower(t.subject),lower(?3))
                OR instr(lower(t.message),lower(?3))
                OR EXISTS(SELECT 1 FROM board_posts r WHERE r.project_path=t.project_path
                          AND r.topic_id=t.id AND instr(lower(r.message),lower(?3))))
            ORDER BY latest.id DESC LIMIT ?4"
        ))?;
        let mut topics = stmt
            .query_map(
                params![project, before.unwrap_or(i64::MAX), query, limit as i64 + 1],
                summary,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = topics.len() > limit;
        topics.truncate(limit);
        Ok(json!({"topics": topics, "has_more": more}))
    }

    pub fn board_thread(
        &self,
        project: &str,
        topic: i64,
        before: Option<i64>,
        after: Option<i64>,
        last: usize,
    ) -> Result<Option<Value>> {
        let db = self.connection();
        let Some(topic_summary) = db
            .query_row(
                &format!("{SUMMARY} AND t.id=?2"),
                params![project, topic],
                summary,
            )
            .optional()?
        else {
            return Ok(None);
        };
        let message: String = db.query_row(
            "SELECT message FROM board_posts WHERE id=?1",
            [topic],
            |row| row.get(0),
        )?;
        // After walks forwards from a known reply. Otherwise take the newest
        // page before the cursor. Always present the result in reading order.
        let order = if after.is_some() { "ASC" } else { "DESC" };
        let mut stmt = db.prepare(&format!(
            "SELECT id,author,created_at,message FROM board_posts
             WHERE project_path=?1 AND topic_id=?2 AND id>?3 AND id<?4 ORDER BY id {order} LIMIT ?5"
        ))?;
        let mut replies = stmt
            .query_map(
                params![
                    project,
                    topic,
                    after.unwrap_or(0),
                    before.unwrap_or(i64::MAX),
                    last as i64 + 1
                ],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "author": r.get::<_, String>(1)?,
                        "created_at": r.get::<_, String>(2)?,
                        "message": r.get::<_, String>(3)?,
                    }))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = replies.len() > last;
        replies.truncate(last);
        if after.is_none() {
            replies.reverse();
        }
        Ok(Some(json!({
            "topic": topic_summary,
            "message": message,
            "replies": replies,
            "has_more": more,
        })))
    }
}
