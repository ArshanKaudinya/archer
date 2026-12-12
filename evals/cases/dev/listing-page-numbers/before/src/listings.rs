use crate::paging;

const PER_PAGE: usize = 20;

pub struct Listing {
    pub id: u64,
    pub title: String,
}

pub struct Query {
    /// Absent on the first request.
    pub page: Option<usize>,
}

pub fn render(listings: &[Listing], query: &Query) -> Vec<String> {
    let current = query.page.unwrap_or(0);
    paging::page(listings, current, PER_PAGE)
        .iter()
        .map(|listing| format!("{} {}", listing.id, listing.title))
        .collect()
}

pub fn next_page(query: &Query) -> usize {
    query.page.unwrap_or(0) + 1
}
