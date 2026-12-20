//! Project board history is independent of chat revisions and read positions.
use super::{ReadTransaction, StateDatabase};
use crate::{Result, StorageError};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::iso_now;

/// A remote board host and its canonical project path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardBinding {
    pub environment_id: String,
    pub project_path: String,
}

pub(crate) fn board_binding_in(
    db: &Connection,
    local_project_path: &str,
) -> Result<Option<BoardBinding>> {
    Ok(db
        .query_row(
            "SELECT environment_id, project_path FROM board_bindings WHERE local_project_path=?1",
            [local_project_path],
            |row| {
                Ok(BoardBinding {
                    environment_id: row.get(0)?,
                    project_path: row.get(1)?,
                })
            },
        )
        .optional()?)
}

impl StateDatabase {
    pub fn board_binding(&self, local_project_path: &str) -> Result<Option<BoardBinding>> {
        self.read_connection(|db| board_binding_in(db, local_project_path))
    }

    /// Returns false if the local project vanished or its board changed.
    pub fn set_board_binding(
        &self,
        local_project_path: &str,
        expected: Option<&BoardBinding>,
        desired: Option<&BoardBinding>,
    ) -> Result<bool> {
        self.write_connection(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let registered: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_path=?1)",
                [local_project_path],
                |row| row.get(0),
            )?;
            if !registered || board_binding_in(&tx, local_project_path)?.as_ref() != expected {
                return Ok(false);
            }
            if expected == desired {
                return Ok(true);
            }
            if let Some(binding) = desired {
                tx.execute(
                    "INSERT INTO board_bindings(local_project_path,environment_id,project_path)
                     VALUES (?1,?2,?3) ON CONFLICT(local_project_path) DO UPDATE SET
                     environment_id=excluded.environment_id, project_path=excluded.project_path",
                    params![
                        local_project_path,
                        binding.environment_id,
                        binding.project_path
                    ],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM board_bindings WHERE local_project_path=?1",
                    [local_project_path],
                )?;
            }
            crate::workspace_triggers::disarm_board_follows(&tx, local_project_path)?;
            tx.commit()?;
            Ok(true)
        })
    }

    pub fn create_board_topic(
        &self,
        project: &str,
        author: &str,
        subject: &str,
        message: &str,
    ) -> Result<i64> {
        Ok(self
            .create_board_topic_once(project, author, subject, message, None)?
            .0)
    }

    /// Returns (post ID, inserted). Exact retries return the original ID.
    pub fn create_board_topic_once(
        &self,
        project: &str,
        author: &str,
        subject: &str,
        message: &str,
        client_post_id: Option<&str>,
    ) -> Result<(i64, bool)> {
        self.write_board_post(
            project,
            None,
            author,
            Some(subject),
            message,
            client_post_id,
        )?
        .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows.into())
    }

    pub fn reply_to_board_topic(
        &self,
        project: &str,
        topic: i64,
        author: &str,
        message: &str,
    ) -> Result<Option<i64>> {
        Ok(self
            .reply_to_board_topic_once(project, topic, author, message, None)?
            .map(|(id, _)| id))
    }

    /// Returns (post ID, inserted), or None if the target is not a topic in this project.
    pub fn reply_to_board_topic_once(
        &self,
        project: &str,
        topic: i64,
        author: &str,
        message: &str,
        client_post_id: Option<&str>,
    ) -> Result<Option<(i64, bool)>> {
        self.write_board_post(project, Some(topic), author, None, message, client_post_id)
    }

    fn write_board_post(
        &self,
        project: &str,
        topic: Option<i64>,
        author: &str,
        subject: Option<&str>,
        message: &str,
        client_post_id: Option<&str>,
    ) -> Result<Option<(i64, bool)>> {
        self.write_connection(|db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if board_binding_in(&tx, project)?.is_some() {
                return Err(StorageError::InvalidConversationInput {
                    reason: "This project uses a remote board. Refresh before posting.".into(),
                });
            }
            if let Some(key) = client_post_id {
                let prior: Option<(i64, bool)> = tx.query_row(
                    "SELECT id, topic_id IS ?4 AND subject IS ?5 AND message=?6 FROM board_posts
                     WHERE project_path=?1 AND author=?2 AND client_post_id=?3",
                    params![project, author, key, topic, subject, message],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?;
                if let Some((id, same)) = prior {
                    if !same {
                        return Err(StorageError::InvalidConversationInput {
                            reason: "client_post_id already belongs to a different board post."
                                .into(),
                        });
                    }
                    return Ok(Some((id, false)));
                }
            }
            let id = tx
                .query_row(
                    "INSERT INTO board_posts(
                        project_path,topic_id,author,subject,message,created_at,client_post_id
                     )
                     SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE ?2 IS NULL OR EXISTS (
                        SELECT 1 FROM board_posts
                        WHERE project_path=?1 AND id=?2 AND topic_id IS NULL
                     ) RETURNING id",
                    params![
                        project,
                        topic,
                        author,
                        subject,
                        message,
                        iso_now(),
                        client_post_id
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            tx.commit()?;
            Ok(id.map(|id| (id, true)))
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
    pub fn board_binding(&self, local_project_path: &str) -> Result<Option<BoardBinding>> {
        board_binding_in(self.connection(), local_project_path)
    }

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
