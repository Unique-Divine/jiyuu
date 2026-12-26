//! Pattern search builds page and count SQL together so every placeholder
//! has the same index in both statements.
use std::ffi::CStr;

pub(super) fn glob(p: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = p.iter().copied().peekable();
    while let Some(b) = bytes.next() {
        match b {
            b'*' if bytes.next_if_eq(&b'*').is_some() => {
                if out.last() == Some(&b'/') {
                    out.pop();
                }
                out.push(b'%');
                bytes.next_if_eq(&b'/');
            }
            b'*' => out.push(b'%'),
            b'?' => out.push(b'_'),
            _ => out.push(b),
        }
    }
    out
}

pub(super) fn hints(p: &[u8], limit: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if p.contains(&b'|') || limit == 0 {
        return out;
    }
    let mut segment = Vec::new();
    let mut bytes = p.iter().copied();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            if let Some(literal) = bytes.next()
                && segment.len() < 255
            {
                segment.push(literal);
            }
        } else if b".*+?^$()[]{}".contains(&b) {
            if segment.len() >= 3 {
                out.push(std::mem::take(&mut segment));
                if out.len() == limit {
                    return out;
                }
            }
            segment.clear();
        } else if segment.len() < 255 {
            segment.push(b);
        }
    }
    if segment.len() >= 3 {
        out.push(segment);
    }
    out
}

pub(super) fn prefix(p: &[u8], limit: usize) -> &[u8] {
    let Some(rest) = p.strip_prefix(b"^") else {
        return &[];
    };
    if rest.contains(&b'|') {
        return &[];
    }
    let mut n = rest
        .iter()
        .take(limit)
        .take_while(|&&c| {
            (b' '..=b'~').contains(&c) && !b".[]()*+?{}|^$\\".contains(&c)
        })
        .count();
    if n > 0 && rest.get(n).is_some_and(|c| b"*+?{\\".contains(c)) {
        n -= 1;
    }
    &rest[..n]
}

fn ranges(p: &[u8], sensitive: bool) -> Vec<Vec<u8>> {
    if p.is_empty() {
        return Vec::new();
    }
    let mut variants = vec![Vec::new()];
    for &c in p {
        if !sensitive && c.is_ascii_alphabetic() {
            if variants.len() == 8 {
                break;
            }
            variants = variants
                .into_iter()
                .flat_map(|mut lo| {
                    let mut hi = lo.clone();
                    lo.push(c.to_ascii_uppercase());
                    hi.push(c.to_ascii_lowercase());
                    [lo, hi]
                })
                .collect();
        } else {
            for variant in &mut variants {
                variant.push(c);
            }
        }
    }
    variants
}

type Filter<'a> = Option<&'a CStr>;
pub(super) struct Filters<'a> {
    pub project: Filter<'a>,
    pub label: Filter<'a>,
    pub name: Filter<'a>,
    pub qn: Filter<'a>,
    pub file: Filter<'a>,
    pub rel: Filter<'a>,
    pub kind: Filter<'a>,
    pub namespace: Filter<'a>,
    pub min: i32,
    pub max: i32,
    pub limit: i32,
    pub offset: i32,
    pub sensitive: bool,
    pub exclude_entry: bool,
    pub excluded: Option<Vec<&'a CStr>>,
}
pub(super) struct Plan {
    pub page: String,
    pub total: String,
    pub values: Vec<Vec<u8>>,
}

fn contains(bytes: &[u8]) -> Vec<u8> {
    [b"%".as_slice(), bytes, b"%"].concat()
}

impl Filters<'_> {
    pub fn degree(&self) -> bool {
        self.min >= 0 || self.max >= 0
    }
    pub fn plan(
        &self,
        adjacent: bool,
        valid: impl Fn(&CStr, bool) -> bool,
    ) -> Plan {
        let mut values = Vec::new();
        let mut bind = |bytes: Vec<u8>| {
            values.push(bytes);
            values.len()
        };
        let mut clauses = Vec::new();
        if let Some(p) = self.project {
            clauses
                .push(format!("n.project = ?{}", bind(p.to_bytes().to_vec())));
        }
        if let Some(p) = self.label.filter(|p| !p.is_empty()) {
            clauses.push(format!("n.label = ?{}", bind(p.to_bytes().to_vec())));
        }
        for (col, pattern) in
            [("n.name", self.name), ("n.qualified_name", self.qn)]
        {
            let Some(p) = pattern else { continue };
            for hint in hints(p.to_bytes(), 2) {
                clauses.push(format!("{col} LIKE ?{}", bind(contains(&hint))));
            }
            let n = bind(p.to_bytes().to_vec());
            clauses.push(if self.sensitive {
                format!("{col} REGEXP ?{n}")
            } else {
                format!("iregexp(?{n}, {col})")
            });
        }
        if let Some(file) = self.file {
            let p = file.to_bytes();
            let like = if p.contains(&b'*') || p.contains(&b'?') {
                glob(p)
            } else {
                contains(p)
            };
            clauses.push(format!("n.file_path LIKE ?{}", bind(like)));
        }
        if let Some(k) = self.kind.filter(|k| !k.is_empty()) {
            clauses.push(format!("(CASE WHEN json_valid(n.properties) THEN json_extract(n.properties,'$.kind') END) = ?{}",bind(k.to_bytes().to_vec())));
        }
        if let Some(ns) = self.namespace.filter(|k| !k.is_empty()) {
            clauses.push(format!(r#"(CASE WHEN json_valid(n.properties) THEN json_extract(n.properties,'$.obj_key') END) LIKE ('%/%/' || replace(replace(replace(?{},'\','\\'),'%','\%'),'_','\_') || '/%') ESCAPE '\'"#,bind(ns.to_bytes().to_vec())));
        }
        if let Some(rel) = self.rel {
            clauses.push(format!("EXISTS(SELECT 1 FROM edges e WHERE (e.source_id = n.id OR e.target_id = n.id) AND e.type = ?{})",bind(rel.to_bytes().to_vec())));
        }
        if self.exclude_entry {
            clauses.push("NOT (NOT EXISTS(SELECT 1 FROM edges e WHERE e.target_id = n.id AND e.type = 'CALLS') AND EXISTS(SELECT 1 FROM edges e2 WHERE e2.source_id = n.id AND e2.type = 'CALLS'))".into());
        }
        if let Some(labels) = &self.excluded {
            let list = labels
                .iter()
                .map(|s| format!("?{}", bind(s.to_bytes().to_vec())))
                .collect::<Vec<_>>()
                .join(",");
            clauses.push(format!("n.label NOT IN ({list})"));
        }
        let filter = clauses.join(" AND ");
        let select = if adjacent { ADJACENT } else { DEGREES };
        let limit = if self.limit > 0 { self.limit } else { 50 };
        let order = format!(
            " ORDER BY name, project, file_path, qualified_name LIMIT {limit} OFFSET {}",
            self.offset
        );
        if self.project.is_some()
            && !self.degree()
            && let Some(p) = self.name
        {
            let bounds = ranges(prefix(p.to_bytes(), 63), self.sensitive);
            if !bounds.is_empty()
                && values.len() + 2 * bounds.len() <= 48
                && valid(p, self.sensitive)
            {
                let mut pages = Vec::new();
                let mut totals = Vec::new();
                for lo in bounds {
                    let mut hi = lo.clone();
                    if let Some(last) = hi.last_mut() {
                        *last += 1;
                    }
                    values.extend([lo, hi]);
                    let high = values.len();
                    let from = format!(
                        " FROM nodes n WHERE ({filter}) AND n.name >= ?{} AND n.name < ?{high}",
                        high - 1
                    );
                    pages.push(format!("{select}{from}"));
                    totals.push(format!("(SELECT COUNT(*){from})"));
                }
                return Plan {
                    page: pages.join(" UNION ALL ") + &order,
                    total: format!("SELECT {}", totals.join(" + ")),
                    values,
                };
            }
        }
        let mut from = " FROM nodes n".to_string();
        if !filter.is_empty() {
            from.push_str(" WHERE ");
            from.push_str(&filter);
        }
        let mut page = format!("{select}{from}");
        let total = if self.degree() {
            let mut tests = Vec::new();
            if self.min >= 0 {
                tests.push(format!("(in_deg + out_deg) >= {}", self.min));
            }
            if self.max >= 0 {
                tests.push(format!("(in_deg + out_deg) <= {}", self.max));
            }
            page =
                format!("SELECT * FROM ({page}) WHERE {}", tests.join(" AND "));
            format!("SELECT COUNT(*) FROM ({page})")
        } else {
            format!("SELECT COUNT(*){from}")
        };
        Plan {
            page: page + &order,
            total,
            values,
        }
    }
}

const DEGREES: &str = "SELECT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.properties, (SELECT COUNT(*) FROM edges e WHERE e.target_id = n.id AND e.type IN ('CALLS', 'USAGE', 'CALL_REFERENCE', 'INHERITS', 'IMPLEMENTS')) AS in_deg, (SELECT COUNT(*) FROM edges e WHERE e.source_id = n.id AND e.type IN ('CALLS', 'USAGE', 'CALL_REFERENCE', 'INHERITS', 'IMPLEMENTS')) AS out_deg ";
const ADJACENT: &str = "SELECT n.id, n.project, n.label, n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.properties, cbm_adj_degree(n.id, 1) AS in_deg, cbm_adj_degree(n.id, 0) AS out_deg ";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optional_tail_and_case_ranges() {
        assert_eq!(prefix(b"^abC+?", 63), b"ab");
        assert!(prefix(b"^bad|ok", 63).is_empty());
        let variants = ranges(b"abc-d", false);
        assert_eq!(variants.len(), 8);
        assert_eq!(variants[0], b"ABC-");
        assert_eq!(variants[7], b"abc-");
    }
}
