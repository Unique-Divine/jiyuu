use super::gather::{Gathered, SearchResult};
use super::{Request, Response};
use std::ffi::CString;

fn render(data: &Gathered, json: bool) -> String {
    let mut request = Request::parse(b"{}");
    request.json = json;
    request.results.limit = data.results.len();
    request.raw.limit = data.raw.len();
    Response::new(&request, data, c"")
        .render_fixture()
        .unwrap()
        .into_string()
        .unwrap()
}

pub(crate) fn rows(
    names: &[String; 2],
    files: &[String; 2],
    json: bool,
) -> String {
    let data = Gathered {
        results: names
            .iter()
            .zip(files)
            .map(|(name, file)| {
                SearchResult::fixture(
                    &CString::new(name.as_str()).unwrap(),
                    &CString::new(file.as_str()).unwrap(),
                )
            })
            .collect(),
        grep_count: names.len(),
        ..Gathered::default()
    };
    render(&data, json)
}

pub(crate) fn preview(
    bytes: &[u8],
    offset: Option<usize>,
    json: bool,
) -> String {
    let row = super::gather::RawMatch::new(
        c"fixture.raw".to_owned(),
        7,
        bytes,
        offset,
        None,
    );
    let data = Gathered {
        raw_count: 1,
        raw_content_truncated: usize::from(row.truncated()),
        raw: vec![row],
        grep_count: 1,
        ..Gathered::default()
    };
    render(&data, json)
}
