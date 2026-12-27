//! Re-pointing an entry at another address (OV3, D4): the same entry, with the new origin.
//! OV4g calls [`Shell::repoint_instance`] too, when it finds that an instance moved.

use super::{ApiError, Host, InstanceApi, Shell, ShellError, TokenStore, lock};
use crate::instances::Removal;
use crate::join::{self, Target};
use crate::origin::Origin;
use crate::version::VersionError;

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// Gives the entry `id` the address `address` (the rules of a bare Join address: `https`, or
    /// `http` on this computer; no user, path or query). The entry keeps its id, its name and
    /// its notified set; it stops being the local entry; its windows close, its sign-in at the
    /// old address is revoked (best effort) and deleted, and its web data is cleared, so "Sign
    /// in" shows. The local server, if the entry was its entry, keeps running under its record.
    ///
    /// The address is read and version-checked first: when that fails nothing changes. Then the
    /// instance's lock is taken and the entry is fenced as a sign-out fences it: its pending
    /// sign-ins are cancelled and its credential generation moves on, so a sign-in exchange
    /// that began against the old address stores no token when it ends, and an open waits.
    /// The cleanup is journaled with the sign-outs, so a step that fails is retried at the next
    /// start and before the entry opens.
    ///
    /// An address that is already the entry's own is refused.
    ///
    /// # Errors
    /// [`ShellError::NotFound`]; [`ShellError::JoinInvalid`] for input that is not an address;
    /// [`ShellError::RepointSame`]; [`ShellError::RepointDuplicate`] for another entry's address;
    /// [`ShellError::RepointUnanswered`] when nothing answers like Wrapt there (an instance that
    /// needs a newer app says so); [`ShellError::RepointCleanup`] when the address changed but a
    /// cleanup step did not finish.
    pub async fn repoint_instance(&self, id: &str, address: &str) -> Result<(), ShellError> {
        self.instance(id)?;
        let origin = match join::parse(address, None) {
            Ok(Target::Bare(origin)) => origin,
            _ => return Err(ShellError::JoinInvalid),
        };
        self.free_for(id, &origin)?;
        self.check_instance(origin.as_str())
            .await
            .map_err(|e| match e {
                ShellError::Api(ApiError::Version(VersionError::UpdateRequired { .. })) => e,
                ShellError::Api(_) | ShellError::Store(_) => ShellError::RepointUnanswered,
                other => other,
            })?;

        let _guard = self.instance_lock(id).await;
        // Under the lock: the entry or the list may have changed while the check was in flight.
        let current = self.instance(id)?;
        self.free_for(id, &origin)?;

        // The fence, as a sign-out's: before the token is read, so an exchange that ends later
        // is dropped, and one that ended before it is the token read below.
        lock(&self.logins).drop_instance(id);
        lock(&self.active).remove(id);
        self.bump_generation(id);
        let entry = Removal {
            id: id.to_owned(),
            origin: current.origin.as_str().to_owned(),
            revoked: false,
        };
        let journaled = lock(&self.signouts).get(id).is_some();
        lock(&self.signouts).add(entry.clone())?;
        if let Err(e) = lock(&self.store).repoint(id, &origin) {
            if !journaled {
                let _ = lock(&self.signouts).finish(id);
            }
            return Err(match e {
                crate::instances::StoreError::Duplicate => ShellError::RepointDuplicate,
                other => other.into(),
            });
        }
        self.host.instances_changed(&self.instances());

        // The old server may be gone or moved: whatever it answers, the token goes.
        if let Ok(Some(token)) = self.tokens.get(id) {
            let _ = self.api.revoke_current(&current.origin, &token).await;
        }
        let _ = lock(&self.signouts).mark_revoked(id);
        self.finish_signout(&entry).await.map_err(|e| match e {
            ShellError::SignOutCleanup => ShellError::RepointCleanup,
            other => other,
        })
    }

    /// The origin is not the one the entry has, and no other entry has it.
    fn free_for(&self, id: &str, origin: &Origin) -> Result<(), ShellError> {
        let store = lock(&self.store);
        match store.find_by_origin(origin) {
            Some(found) if found.id == id => Err(ShellError::RepointSame),
            Some(_) => Err(ShellError::RepointDuplicate),
            None => Ok(()),
        }
    }
}
