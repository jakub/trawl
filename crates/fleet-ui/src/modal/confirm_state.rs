// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure confirm-dialog state.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmState<T>(Option<T>);

impl<T> Default for ConfirmState<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> ConfirmState<T> {
    pub fn request(&mut self, payload: T) {
        self.0 = Some(payload);
    }

    pub fn cancel(&mut self) {
        self.0 = None;
    }

    pub fn take(&mut self) -> Option<T> {
        self.0.take()
    }

    #[must_use]
    pub fn pending(&self) -> Option<&T> {
        self.0.as_ref()
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.0.is_some()
    }
}
