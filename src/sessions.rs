//! Sessions that were started elsewhere: finding them, and making them threads of ours.
//! The provider's own copy never changes, and later prompts continue it.

use crate::actor::{Request, save_history};
use crate::agent::PastTurn;
use crate::hub::Hub;
use crate::model::*;
use crate::store;
use anyhow::{Result, bail};
use std::path::Path;

const MAX_SHOWN: usize = 200;

impl Hub {
    pub async fn sessions(&self, q: SessionQuery) -> Result<Sessions> {
        let folder = q.folder.as_deref().map(str::trim).filter(|f| !f.is_empty());
        let mut all = self.providers.sessions(q.provider, folder).await?;
        let text = q.text.unwrap_or_default().trim().to_lowercase();
        all.retain(|s| {
            (q.scripted || !s.scripted)
                && folder.is_none_or(|f| Path::new(&s.cwd).starts_with(f))
                && (s.title.to_lowercase().contains(&text) || s.cwd.to_lowercase().contains(&text))
        });
        all.sort_by(|a, b| (b.updated_at, &a.id).cmp(&(a.updated_at, &b.id)));
        let more = all.len().saturating_sub(MAX_SHOWN);
        all.truncate(MAX_SHOWN);
        let ours = self.store.read(move |db, _| store::by_session(db, q.provider)).await?;
        for s in &mut all {
            s.thread = ours.get(&s.id).cloned();
        }
        Ok(Sessions { sessions: all, more })
    }

    /// Makes a thread of a session. If there is one already, adds the turns it does not have.
    pub async fn import(&self, mut p: Import) -> Result<Imported> {
        p.model = p.model.filter(|m| !m.trim().is_empty());
        // Two at once would make two threads.
        let _one_at_a_time = self.importing.lock().await;
        let old = self.store.read(move |db, _| store::by_session(db, p.provider)).await?.remove(&p.session);
        if p.provider == Provider::Antigravity {
            if old.is_some() {
                bail!("this session is already here, and Antigravity cannot tell which of its turns are new");
            }
            if p.access == Access::ReadOnly {
                bail!("Antigravity cannot continue its own sessions read-only");
            }
        }
        if let Some(id) = &old {
            self.ask(id, |reply| Request::Rest { model: p.model.clone(), reply }).await?;
        }
        let past = self.providers.session(p.provider, &p.session, &p.cwd).await?;
        if past.turns.is_empty() {
            bail!("this session has no prompts");
        }
        let dir = self.config.output_dir();
        self.store
            .write(move |tx| {
                let id = match old {
                    Some(id) => id,
                    None => {
                        let thread = Thread {
                            id: new_id(),
                            provider: p.provider,
                            cwd: past.cwd,
                            model: p.model,
                            effort: None,
                            access: p.access,
                            native_id: Some(p.session),
                            worktree: None,
                            delegate: false,
                            parent_turn: None,
                            forked_from: None,
                            title: past.title,
                        };
                        tx.add_thread(&thread)?;
                        let sql = "UPDATE thread SET native_id = ?2, created_at = ?3 WHERE id = ?1";
                        let made = past.turns[0].created_at;
                        tx.db.execute(sql, rusqlite::params![thread.id, thread.native_id, made])?;
                        thread.id
                    }
                };
                let turns = tx.quietly(|tx| add_turns(tx, &id, past.turns, &dir))?;
                tx.set_archived(&id, false)?;
                let thread = store::thread(&tx.db, &id)?.expect("just saved");
                Ok(Imported { thread, turns })
            })
            .await
    }
}

fn add_turns(tx: &mut store::Tx, thread_id: &str, past: Vec<PastTurn>, dir: &Path) -> Result<usize> {
    let known = store::turns(&tx.db, thread_id)?;
    if known.iter().any(|t| !t.status.is_over()) {
        bail!("the thread is working; stop it first");
    }
    let mut added = 0;
    for p in past {
        let old = known.iter().find(|t| t.id == p.native_id || t.native_id.as_ref() == Some(&p.native_id));
        // It may have been read while it was still at work.
        if old.is_some_and(|t| t.status != TurnStatus::Interrupted || p.status == TurnStatus::Interrupted) {
            continue;
        }
        added += usize::from(old.is_none());
        let turn = Turn {
            id: old.map_or_else(new_id, |t| t.id.clone()),
            thread_id: thread_id.to_owned(),
            prompt: p.prompt,
            status: p.status,
            native_id: Some(p.native_id),
            error: p.error.filter(|_| p.status != TurnStatus::Completed),
            created_at: p.created_at,
            ended_at: Some(p.ended_at),
        };
        tx.save_turn(&turn)?;
        save_history(tx, &turn, p.items, dir)?;
    }
    Ok(added)
}
