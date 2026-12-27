//! Lazy list pagination (DT7a D5): `starting_after` is the id of a page's last item, the next
//! page is requested only when the previous one is consumed, an error is yielded once and ends
//! the stream. Items are each item's exact text inside the page body.

use std::collections::VecDeque;

use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::client::StripeClient;
use crate::error::StripeError;
use crate::raw::{Fetched, RawObject};

/// The page size when none is given: Stripe's maximum.
pub const DEFAULT_LIMIT: u32 = 100;
/// The largest page Stripe serves.
pub const MAX_LIMIT: u32 = 100;

/// A lazy stream of the objects of one list (or one of its remaining pages).
pub type Pages<'a> = BoxStream<'a, Result<Fetched<RawObject>, StripeError>>;

/// One page of a list, fetched on its own.
#[derive(Debug, Clone)]
pub struct ListedPage {
    /// The items, each the item's exact text.
    pub items: Vec<Fetched<RawObject>>,
    /// Whether Stripe has more after this page.
    pub has_more: bool,
}

/// What to list: a page size, a place to resume from, a `created` window and anything else
/// Stripe's list endpoint takes (`expand[]`, `status`, `customer`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListParams {
    /// Items per page, 1 to 100; 100 when `None`. Anything else is refused locally.
    pub limit: Option<u32>,
    /// Resume after this object id (a previous run's cursor).
    pub starting_after: Option<String>,
    /// `created[gte]`, Unix seconds.
    pub created_gte: Option<i64>,
    /// `created[lt]`, Unix seconds.
    pub created_lt: Option<i64>,
    /// Further parameters, sent as given and after the ones above.
    pub extra: Vec<(String, String)>,
}

impl ListParams {
    /// The query of the first request, or the local refusal.
    pub(crate) fn query(&self) -> Result<Vec<(String, String)>, StripeError> {
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(StripeError::invalid_local("invalid_limit"));
        }
        let mut q = vec![("limit".to_owned(), limit.to_string())];
        if let Some(gte) = self.created_gte {
            q.push(("created[gte]".to_owned(), gte.to_string()));
        }
        if let Some(lt) = self.created_lt {
            q.push(("created[lt]".to_owned(), lt.to_string()));
        }
        q.extend(self.extra.iter().cloned());
        Ok(q)
    }
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Box<RawValue>>,
    has_more: bool,
}

struct State<'a> {
    client: &'a StripeClient,
    path: String,
    query: Vec<(String, String)>,
    buf: VecDeque<Fetched<RawObject>>,
    cursor: Option<String>,
    more: bool,
    /// An error to yield once `buf` is drained.
    tail: Option<StripeError>,
}

impl StripeClient {
    /// Lists the objects at `path` (`/v1/customers`), lazily: the first request is sent on the
    /// first poll, each next page only when the previous page's items were consumed. Each item
    /// carries the metadata of the page it came from. The stream ends when `has_more` is false
    /// or a page is empty; an error is yielded once and ends it.
    ///
    /// Boxed so that the stream borrows only the client, never the arguments.
    pub fn list(&self, path: &str, params: ListParams) -> Pages<'_> {
        match params.query() {
            Ok(mut query) => {
                let cursor = params.starting_after;
                if let Some(c) = &cursor {
                    query.push(("starting_after".to_owned(), c.clone()));
                }
                self.pages(path.to_owned(), query, Vec::new(), cursor, true)
            }
            Err(e) => refused(e),
        }
    }

    /// One page of the list at `path`: the request for `params.limit` items after
    /// `params.starting_after`, answered as it is (no follow-up request).
    ///
    /// # Errors
    /// A [`StripeError`] for a refused parameter, the limiter, Stripe's refusal or a body that is
    /// not a list page.
    pub async fn list_page(
        &self,
        path: &str,
        params: ListParams,
    ) -> Result<ListedPage, StripeError> {
        let mut query = params.query()?;
        if let Some(c) = &params.starting_after {
            query.push(("starting_after".to_owned(), c.clone()));
        }
        let fetched = self.get_raw(path, &query).await?;
        let page: Page = serde_json::from_slice(&fetched.value)
            .map_err(|_| StripeError::BadResponse("a list page"))?;
        let meta = fetched.map(|_| ());
        let mut items = Vec::with_capacity(page.data.len());
        for raw in &page.data {
            let object = RawObject::from_raw_value(raw)?;
            items.push(meta.clone().map(|()| object));
        }
        Ok(ListedPage {
            items,
            has_more: page.has_more,
        })
    }

    /// The stream over `buffered` items already in hand, then (when `more`) the pages that
    /// follow `cursor`. `query` has no `starting_after`; the cursor is added per request.
    pub(crate) fn pages(
        &self,
        path: String,
        mut query: Vec<(String, String)>,
        buffered: Vec<Fetched<RawObject>>,
        cursor: Option<String>,
        more: bool,
    ) -> Pages<'_> {
        query.retain(|(k, _)| k != "starting_after");
        let state = State {
            client: self,
            path,
            query,
            buf: buffered.into(),
            cursor,
            more,
            tail: None,
        };
        Box::pin(stream::unfold(state, next).fuse())
    }
}

/// A stream of one local error and nothing sent.
pub(crate) fn refused<'a>(error: StripeError) -> Pages<'a> {
    Box::pin(stream::once(async move { Err(error) }))
}

async fn next(mut st: State<'_>) -> Option<(Result<Fetched<RawObject>, StripeError>, State<'_>)> {
    loop {
        if let Some(item) = st.buf.pop_front() {
            return Some((Ok(item), st));
        }
        if let Some(error) = st.tail.take() {
            st.more = false;
            return Some((Err(error), st));
        }
        if !st.more {
            return None;
        }
        let mut query = st.query.clone();
        if let Some(c) = &st.cursor {
            query.push(("starting_after".to_owned(), c.clone()));
        }
        let fetched = match st.client.get_raw(&st.path, &query).await {
            Ok(f) => f,
            Err(e) => {
                st.more = false;
                return Some((Err(e), st));
            }
        };
        let page: Page = match serde_json::from_slice(&fetched.value) {
            Ok(p) => p,
            Err(_) => {
                st.more = false;
                return Some((Err(StripeError::BadResponse("a list page")), st));
            }
        };
        let meta = fetched.map(|_| ());
        for raw in &page.data {
            match RawObject::from_raw_value(raw) {
                Ok(object) => st.buf.push_back(meta.clone().map(|()| object)),
                Err(e) => {
                    st.tail = Some(e);
                    break;
                }
            }
        }
        st.more = page.has_more && !page.data.is_empty() && st.tail.is_none();
        if st.more {
            match st.buf.back().and_then(|f| f.value.id()) {
                Some(id) => st.cursor = Some(id.to_owned()),
                None => {
                    st.more = false;
                    st.tail = Some(StripeError::BadResponse("a list item id"));
                }
            }
        }
    }
}
