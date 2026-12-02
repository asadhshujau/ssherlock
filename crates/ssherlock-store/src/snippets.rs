//! Snippets and snippet packages: their [`Repository`](crate::Repository) implementations.
//!
//! **Store** layer of the snippets feature. Tags live in `snippet_tags`, as hosts' tags live in
//! `host_tags`.

use std::collections::{BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension, Row, params};
use ssherlock_core::Id;
use ssherlock_core::hosts::Tag;
use ssherlock_core::snippets::{Snippet, SnippetPackage};

use crate::StoreError;
use crate::rows::{RowReader, Rows, clear_setting};

const SNIPPET_COLUMNS: &str = "id, label, script, description, package_id, created_at, updated_at";
const PACKAGE_COLUMNS: &str = "id, name, created_at, updated_at";

/// A `snippets` row as stored, before parsing.
struct SnippetRow {
    id: String,
    label: String,
    script: String,
    description: String,
    package_id: Option<String>,
    created_at: String,
    updated_at: String,
}

impl SnippetRow {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            label: row.get(1)?,
            script: row.get(2)?,
            description: row.get(3)?,
            package_id: row.get(4)?,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
        })
    }

    fn into_snippet(self, tags: BTreeSet<Tag>) -> Result<Snippet, StoreError> {
        let r = RowReader {
            table: "snippets",
            id: &self.id,
        };
        Ok(Snippet {
            id: r.id()?,
            package: r.parse_opt("package_id", self.package_id.as_deref())?,
            created_at: r.time("created_at", &self.created_at)?,
            updated_at: r.time("updated_at", &self.updated_at)?,
            label: self.label,
            script: self.script,
            description: self.description,
            tags,
        })
    }
}

/// Every snippet's tags by snippet id, or only `snippet`'s.
fn tags(
    conn: &Connection,
    snippet: Option<&str>,
) -> Result<HashMap<String, BTreeSet<Tag>>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT snippet_id, tag FROM snippet_tags WHERE ?1 IS NULL OR snippet_id = ?1",
    )?;
    let mut tags: HashMap<String, BTreeSet<Tag>> = HashMap::new();
    for row in stmt.query_map([snippet], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (snippet_id, tag) = row?;
        let tag = RowReader {
            table: "snippet_tags",
            id: &snippet_id,
        }
        .parse("tag", &tag)?;
        tags.entry(snippet_id).or_default().insert(tag);
    }
    Ok(tags)
}

impl Rows for Snippet {
    fn get(conn: &Connection, id: Id<Self>) -> Result<Option<Self>, StoreError> {
        let id = id.to_string();
        let row = conn
            .prepare_cached(&format!(
                "SELECT {SNIPPET_COLUMNS} FROM snippets WHERE id = ?1"
            ))?
            .query_row([&id], SnippetRow::read)
            .optional()?;
        let Some(row) = row else {
            return Ok(None);
        };
        let tags = tags(conn, Some(&id))?.remove(&id).unwrap_or_default();
        row.into_snippet(tags).map(Some)
    }

    fn list(conn: &Connection) -> Result<Vec<Self>, StoreError> {
        let mut all_tags = tags(conn, None)?;
        let mut stmt = conn.prepare_cached(&format!("SELECT {SNIPPET_COLUMNS} FROM snippets"))?;
        let rows = stmt.query_map([], SnippetRow::read)?;
        rows.map(|row| {
            let row = row?;
            let tags = all_tags.remove(&row.id).unwrap_or_default();
            row.into_snippet(tags)
        })
        .collect()
    }

    fn upsert(conn: &Connection, snippet: &Self) -> Result<(), StoreError> {
        snippet.validate()?;
        let id = snippet.id.to_string();
        conn.prepare_cached(&format!(
            "INSERT INTO snippets ({SNIPPET_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (id) DO UPDATE SET
                label = excluded.label,
                script = excluded.script,
                description = excluded.description,
                package_id = excluded.package_id,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at"
        ))?
        .execute(params![
            id,
            snippet.label,
            snippet.script,
            snippet.description,
            snippet.package.map(|p| p.to_string()),
            snippet.created_at.to_string(),
            snippet.updated_at.to_string(),
        ])?;
        conn.prepare_cached("DELETE FROM snippet_tags WHERE snippet_id = ?1")?
            .execute([&id])?;
        let mut insert =
            conn.prepare_cached("INSERT INTO snippet_tags (snippet_id, tag) VALUES (?1, ?2)")?;
        for tag in &snippet.tags {
            insert.execute([&id, tag.as_str()])?;
        }
        Ok(())
    }

    /// Deletes the snippet, and stops every host and group from running it on connect.
    fn delete(conn: &Connection, id: Id<Self>) -> Result<(), StoreError> {
        let id = id.to_string();
        conn.prepare_cached("DELETE FROM snippets WHERE id = ?1")?
            .execute([&id])?;
        clear_setting(conn, "startup_snippet", &id)
    }
}

/// A `snippet_packages` row as stored, before parsing.
struct PackageRow {
    id: String,
    name: String,
    created_at: String,
    updated_at: String,
}

impl PackageRow {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            updated_at: row.get(3)?,
        })
    }

    fn into_package(self) -> Result<SnippetPackage, StoreError> {
        let r = RowReader {
            table: "snippet_packages",
            id: &self.id,
        };
        Ok(SnippetPackage {
            id: r.id()?,
            created_at: r.time("created_at", &self.created_at)?,
            updated_at: r.time("updated_at", &self.updated_at)?,
            name: self.name,
        })
    }
}

impl Rows for SnippetPackage {
    fn get(conn: &Connection, id: Id<Self>) -> Result<Option<Self>, StoreError> {
        conn.prepare_cached(&format!(
            "SELECT {PACKAGE_COLUMNS} FROM snippet_packages WHERE id = ?1"
        ))?
        .query_row([id.to_string()], PackageRow::read)
        .optional()?
        .map(PackageRow::into_package)
        .transpose()
    }

    fn list(conn: &Connection) -> Result<Vec<Self>, StoreError> {
        let mut stmt =
            conn.prepare_cached(&format!("SELECT {PACKAGE_COLUMNS} FROM snippet_packages"))?;
        let rows = stmt.query_map([], PackageRow::read)?;
        rows.map(|row| row?.into_package()).collect()
    }

    fn upsert(conn: &Connection, package: &Self) -> Result<(), StoreError> {
        package.validate()?;
        conn.prepare_cached(&format!(
            "INSERT INTO snippet_packages ({PACKAGE_COLUMNS}) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET
                name = excluded.name,
                created_at = excluded.created_at,
                updated_at = excluded.updated_at"
        ))?
        .execute(params![
            package.id.to_string(),
            package.name,
            package.created_at.to_string(),
            package.updated_at.to_string(),
        ])?;
        Ok(())
    }

    /// Deletes the package; its snippets stay, in no package.
    fn delete(conn: &Connection, id: Id<Self>) -> Result<(), StoreError> {
        conn.prepare_cached("DELETE FROM snippet_packages WHERE id = ?1")?
            .execute([id.to_string()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use pretty_assertions::assert_eq;
    use ssherlock_core::Timestamp;
    use ssherlock_core::snippets::{SnippetError, SnippetPackageError};

    use super::*;
    use crate::{Repository, Store};

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn sorted(mut snippets: Vec<Snippet>) -> Vec<Snippet> {
        snippets.sort_by_key(|s| s.created_at);
        snippets
    }

    #[test]
    fn snippets_and_packages_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let package = SnippetPackage::new("Docker", at(1));
        store.upsert(&package).unwrap();
        let mut ps = Snippet::new("Containers", "docker ps -a", at(2));
        ps.description = "Every container,\nrunning or not".into();
        ps.tags = Tag::parse_list("docker, ops").unwrap();
        ps.package = Some(package.id);
        let mut uptime = Snippet::new("Uptime", "uptime\n", at(3));
        uptime.tags = Tag::parse_list("ops").unwrap();
        store.upsert_all(&[ps.clone(), uptime.clone()]).unwrap();

        assert_eq!(store.get(ps.id).unwrap().as_ref(), Some(&ps));
        assert_eq!(
            sorted(Repository::<Snippet>::list(&store).unwrap()),
            vec![ps.clone(), uptime.clone()]
        );
        assert_eq!(
            Repository::<SnippetPackage>::list(&store).unwrap(),
            vec![package.clone()]
        );

        // Editing replaces the tags.
        ps.tags = Tag::parse_list("containers").unwrap();
        ps.label = "All containers".into();
        store.upsert(&ps).unwrap();
        assert_eq!(store.get(ps.id).unwrap(), Some(ps.clone()));

        Repository::<Snippet>::delete(&store, uptime.id).unwrap();
        assert_eq!(store.get(uptime.id).unwrap(), None::<Snippet>);
        let orphaned_tags: u32 = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM snippet_tags WHERE snippet_id = ?1",
                    [uptime.id.to_string()],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(orphaned_tags, 0);
    }

    #[test]
    fn deleting_a_snippet_clears_it_as_a_startup_snippet() {
        use ssherlock_core::hosts::{Group, Host};

        let store = Store::open_in_memory().unwrap();
        let tmux = Snippet::new("tmux", "tmux attach", at(1));
        let other = Snippet::new("cd", "cd /srv", at(1));
        store.upsert_all(&[tmux.clone(), other.clone()]).unwrap();
        let mut group = Group::new("prod", None, at(1));
        group.settings.startup_snippet = Some(tmux.id);
        store.upsert(&group).unwrap();
        let mut host = Host::new("example.com".parse().unwrap(), at(1));
        host.settings.startup_snippet = Some(tmux.id);
        host.settings.username = Some("root".into());
        let mut bystander = Host::new("other.example.com".parse().unwrap(), at(1));
        bystander.settings.startup_snippet = Some(other.id);
        store
            .upsert_all(&[host.clone(), bystander.clone()])
            .unwrap();

        Repository::<Snippet>::delete(&store, tmux.id).unwrap();
        let host_after: Host = store.get(host.id).unwrap().unwrap();
        let group_after: Group = store.get(group.id).unwrap().unwrap();
        let bystander_after: Host = store.get(bystander.id).unwrap().unwrap();
        assert_eq!(host_after.settings.startup_snippet, None);
        assert_eq!(host_after.settings.username.as_deref(), Some("root"));
        assert_eq!(group_after.settings.startup_snippet, None);
        assert_eq!(bystander_after.settings.startup_snippet, Some(other.id));
    }

    #[test]
    fn deleting_a_package_keeps_its_snippets() {
        let store = Store::open_in_memory().unwrap();
        let package = SnippetPackage::new("Deploys", at(1));
        store.upsert(&package).unwrap();
        let mut deploy = Snippet::new("Deploy", "make deploy", at(2));
        deploy.package = Some(package.id);
        store.upsert(&deploy).unwrap();

        Repository::<SnippetPackage>::delete(&store, package.id).unwrap();
        assert_eq!(store.get(package.id).unwrap(), None::<SnippetPackage>);
        let kept: Snippet = store.get(deploy.id).unwrap().unwrap();
        assert_eq!(kept.package, None);
        assert_eq!(kept.script, deploy.script);
    }

    #[test]
    fn invalid_snippets_and_packages_are_refused() {
        let store = Store::open_in_memory().unwrap();
        assert!(matches!(
            store.upsert(&Snippet::new("", "ls", at(1))),
            Err(StoreError::InvalidSnippet(SnippetError::LabelEmpty))
        ));
        assert!(matches!(
            store.upsert(&SnippetPackage::new(" ", at(1))),
            Err(StoreError::InvalidSnippetPackage(
                SnippetPackageError::NameEmpty
            ))
        ));
        // A package that doesn't exist.
        let mut stray = Snippet::new("Stray", "ls", at(1));
        stray.package = Some(Id::generate());
        assert!(matches!(store.upsert(&stray), Err(StoreError::Sqlite(_))));
        assert_eq!(Repository::<Snippet>::list(&store).unwrap(), Vec::new());
    }
}
