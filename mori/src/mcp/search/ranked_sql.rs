// The label weight is zero when MATCH already requires that label. Older
// four-column FTS tables ignore the unused body weight.
macro_rules! weights {
    () => {
        "bm25(nodes_fts, 1.0, 1.0, ?11, 1.0, 0.3)"
    };
}

// The contentless FTS table cannot return the qualified name. Read the
// unique (project, qualified_name) key from nodes before cutting the window.
// Keep post-filters outside and use the same window for the page and count.
macro_rules! candidate_window {
    ($limit:literal) => {
        concat!(
            "SELECT nodes_fts.rowid, ",
            weights!(),
            " AS base_rank FROM nodes_fts
              JOIN nodes AS candidate ON candidate.id = nodes_fts.rowid
              WHERE nodes_fts MATCH ?1
              ORDER BY base_rank, candidate.project, candidate.qualified_name LIMIT ",
            $limit
        )
    };
}

macro_rules! node_filters {
    () => {
        r" CROSS JOIN nodes n ON n.id = fts.rowid
           WHERE n.project = ?2
             AND (?7 IS NOT NULL OR n.label NOT IN ('File','Folder','Variable','Project'))
             AND (?6 IS NULL OR n.file_path LIKE ?6)
             AND (?7 IS NULL OR n.label = ?7)
             AND (?9 IS NULL OR (CASE WHEN json_valid(n.properties)
                  THEN json_extract(n.properties,'$.kind') END) = ?9)
             AND (?10 IS NULL OR (CASE WHEN json_valid(n.properties)
                  THEN json_extract(n.properties,'$.obj_key') END)
                  LIKE ('%/%/' || replace(replace(replace(?10,'\','\\'),'%','\%'),
                  '_','\_') || '/%') ESCAPE '\')"
    };
}

// The tests keep these in sync with foundation/constants.h.
macro_rules! callable_labels {
    () => {
        "'Function','Method'"
    };
}

macro_rules! type_like_labels {
    () => {
        "'Class','Struct','Interface','Enum','Type','Trait'"
    };
}

macro_rules! relation_labels {
    () => {
        "'Table','View','Model'"
    };
}

macro_rules! page_projection {
    () => {
        concat!(
            "SELECT n.id, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line,
                    (fts.base_rank
                     - CASE WHEN n.name = ?8 THEN 30.0
                            WHEN lower(n.name) = lower(?8) THEN 20.0 ELSE 0.0 END
                     - CASE WHEN n.label IN (",
            callable_labels!(),
            ") THEN 10.0
                            WHEN n.label = 'Route' THEN 8.0
                            WHEN n.label IN (",
            type_like_labels!(),
            ",",
            relation_labels!(),
            ") THEN 5.0
                            ELSE 0.0 END) AS rank"
        )
    };
}

// The unbounded path can filter matches before scoring and sorting the page.
// Its count never needs scores.
pub(super) const PAGE: &str = concat!(
    page_projection!(),
    " FROM (SELECT rowid, ",
    weights!(),
    " AS base_rank FROM nodes_fts WHERE nodes_fts MATCH ?1) fts",
    node_filters!(),
    " ORDER BY rank, n.qualified_name LIMIT ?3 OFFSET ?4"
);

pub(super) const COUNT: &str = concat!(
    "SELECT COUNT(*) FROM (SELECT rowid FROM nodes_fts WHERE nodes_fts MATCH ?1) fts",
    node_filters!()
);

// The capped page and count share one ranked window. CROSS JOIN keeps the
// bounded ID list on the outside of each node lookup. The left join carries
// the total even when the offset leaves no page rows.
pub(super) const PAGE_WITH_COUNT: &str = concat!(
    "WITH fts AS MATERIALIZED (",
    candidate_window!("?5"),
    "), page AS (",
    page_projection!(),
    " FROM fts",
    node_filters!(),
    " ORDER BY rank, n.qualified_name LIMIT ?3 OFFSET ?4)
     SELECT page.*, totals.total FROM (SELECT COUNT(*) AS total FROM fts",
    node_filters!(),
    ") totals LEFT JOIN page ON TRUE ORDER BY page.rank, page.qualified_name"
);

// The probe needs only the existence of an extra match. It intentionally
// precedes the project and node filters.
pub(super) const PROBE: &str =
    "SELECT 1 FROM nodes_fts WHERE nodes_fts MATCH ?1 LIMIT 1 OFFSET ?2";

#[cfg(test)]
mod tests {
    #[test]
    fn ranked_label_groups_match_the_native_constants() {
        let header = include_str!("../../foundation/constants.h");
        for (name, labels) in [
            ("CBM_SQL_CALLABLE_LABELS", callable_labels!()),
            ("CBM_SQL_TYPE_LIKE_LABELS", type_like_labels!()),
            ("CBM_SQL_RELATION_LABELS", relation_labels!()),
        ] {
            let value = header.lines().find_map(|line| {
                let mut parts = line.splitn(3, ' ');
                (parts.next() == Some("#define") && parts.next() == Some(name))
                    .then(|| parts.next().unwrap().trim().trim_matches('"'))
            });
            assert_eq!(value, Some(labels), "{name}");
        }
    }
}
