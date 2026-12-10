// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure segmented-strip class composition.

use crate::button::Size;

#[derive(Debug, Clone)]
pub struct SegmentedOption {
    pub id: &'static str,
    pub label: &'static str,
}

impl SegmentedOption {
    #[must_use]
    pub fn new(id: &'static str, label: &'static str) -> Self {
        Self { id, label }
    }
}

#[must_use]
pub fn segmented_class(size: Size, full: bool) -> String {
    let mut class = String::from("seg");
    if !matches!(size, Size::Default) {
        class.push_str(" seg-sm");
    }
    if full {
        class.push_str(" seg-full");
    }
    class
}

#[cfg(test)]
mod tests {
    use super::segmented_class;
    use crate::button::Size;

    #[test]
    fn segmented_class_composition() {
        for (size, full, expected) in [
            (Size::Default, false, "seg"),
            (Size::Sm, false, "seg seg-sm"),
            (Size::Xs, false, "seg seg-sm"),
            (Size::Default, true, "seg seg-full"),
            (Size::Sm, true, "seg seg-sm seg-full"),
            (Size::Xs, true, "seg seg-sm seg-full"),
        ] {
            assert_eq!(segmented_class(size, full), expected);
        }
    }
}
