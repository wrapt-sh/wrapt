//! Asking an entry's address whether Wrapt moved (OV4g, D9). Read only: the re-point is
//! [`Shell::repoint_instance`], run by the person's click.

use super::{Host, InstanceApi, Shell, ShellError, TokenStore, lock};
use crate::localserver::State;
use crate::moved::MovedView;

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// `Some` when the entry's address answers "moved" with an address the app accepts. The
    /// local entry is asked only while its server is ready (a server that is not running
    /// answers nothing). A network failure or any other answer is `None`.
    ///
    /// # Errors
    /// [`ShellError::NotFound`] for an unknown entry.
    pub async fn moved_of(&self, id: &str) -> Result<Option<MovedView>, ShellError> {
        let instance = self.instance(id)?;
        if instance.local
            && !self
                .local
                .get()
                .is_some_and(|c| matches!(c.state(), State::Ready { .. }))
        {
            return Ok(None);
        }
        let facts = self.api.fetch_moved(&instance.origin).await;
        // The entry may have been re-pointed or removed while the answer was in flight.
        let still = lock(&self.store)
            .get(id)
            .is_some_and(|i| i.origin == instance.origin);
        Ok(facts.filter(|_| still).map(|f| MovedView {
            moved_to: f.moved_to.as_str().to_owned(),
            delete_at: f.delete_at,
            local: instance.local,
        }))
    }
}
