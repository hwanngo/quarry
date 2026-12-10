//! Per-workspace table and column allowlist.
//!
//! Driven by `schema_entries`: a table the workspace has not registered cannot
//! be queried, and a column marked sensitive has its values masked on the way
//! back. Both checks happen on parsed identifiers, so `"Orders"` and `orders`
//! and `public.orders` resolve to the same entry.

use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct Allowlist {
    /// Lower-cased table names, both bare and schema-qualified. Empty means
    /// unrestricted.
    tables: HashSet<String>,
    /// table (lower-cased, bare) -> sensitive column names (lower-cased).
    sensitive: HashMap<String, BTreeSet<String>>,
}

impl Allowlist {
    /// No allowlist configured: whatever the database role can see is allowed.
    /// Used for the local demo and for a brand-new source before its schema
    /// has been indexed.
    pub fn unrestricted() -> Self {
        Self::default()
    }

    pub fn from_tables<I, S>(tables: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut set = HashSet::new();
        for t in tables {
            let t = t.as_ref().to_lowercase();
            set.insert(t.clone());
            // Register the bare name too, so `public.orders` also allows
            // `orders` — which is how the model usually writes it.
            if let Some((_, bare)) = t.rsplit_once('.') {
                set.insert(bare.to_string());
            }
        }
        Self {
            tables: set,
            sensitive: HashMap::new(),
        }
    }

    pub fn mark_sensitive(&mut self, table: &str, column: &str) {
        let bare = table
            .rsplit_once('.')
            .map_or(table, |(_, b)| b)
            .to_lowercase();
        self.sensitive
            .entry(bare)
            .or_default()
            .insert(column.to_lowercase());
    }

    pub fn is_unrestricted(&self) -> bool {
        self.tables.is_empty()
    }

    /// `true` when this identifier may be read. An unrestricted list allows
    /// everything; otherwise both the qualified and bare spellings are tried.
    pub fn allows_table(&self, name: &str) -> bool {
        if self.is_unrestricted() {
            return true;
        }
        let lowered = name.to_lowercase();
        if self.tables.contains(&lowered) {
            return true;
        }
        match lowered.rsplit_once('.') {
            Some((_, bare)) => self.tables.contains(bare),
            None => false,
        }
    }

    pub fn is_sensitive(&self, table: &str, column: &str) -> bool {
        let bare = table
            .rsplit_once('.')
            .map_or(table, |(_, b)| b)
            .to_lowercase();
        self.sensitive
            .get(&bare)
            .is_some_and(|cols| cols.contains(&column.to_lowercase()))
    }

    /// Sensitive columns across every table, for masking a result whose
    /// provenance per column is not tracked.
    pub fn all_sensitive_columns(&self) -> BTreeSet<String> {
        self.sensitive.values().flatten().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_list_allows_everything() {
        let a = Allowlist::unrestricted();
        assert!(a.allows_table("anything"));
        assert!(a.is_unrestricted());
    }

    #[test]
    fn a_qualified_entry_also_allows_the_bare_name() {
        // Models overwhelmingly write `orders`, not `public.orders`.
        let a = Allowlist::from_tables(["public.orders", "public.customers"]);
        assert!(a.allows_table("orders"));
        assert!(a.allows_table("public.orders"));
        assert!(
            a.allows_table("ORDERS"),
            "identifiers are case-insensitive here"
        );
        assert!(!a.allows_table("pg_user"));
    }

    #[test]
    fn an_unregistered_table_is_refused() {
        let a = Allowlist::from_tables(["orders"]);
        assert!(!a.allows_table("salaries"));
        assert!(!a.allows_table("information_schema.tables"));
    }

    #[test]
    fn sensitive_columns_are_found_by_either_spelling() {
        let mut a = Allowlist::from_tables(["public.customers"]);
        a.mark_sensitive("public.customers", "Email");
        assert!(a.is_sensitive("customers", "email"));
        assert!(a.is_sensitive("public.customers", "EMAIL"));
        assert!(!a.is_sensitive("customers", "city"));
        assert_eq!(a.all_sensitive_columns().len(), 1);
    }
}
