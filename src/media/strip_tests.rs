/*
 * This file is part of mr-gpl-helper.
 *
 * mr-gpl-helper is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
 * License as published by the Free Software Foundation, version 3.
 *
 * mr-gpl-helper is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied
 * warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License along with mr-gpl-helper. If not, see
 * <https://www.gnu.org/licenses/>.
 */

use super::*;

#[test]
fn a_place_among_words_is_found() {
    for text in ["+48.8577+002.2950/", "at 48.8577, -2.2950", "48.857700 N 2.295000 E"] {
        assert!(is_place(text), "{text}");
    }
    for text in ["1984", "Symphony No. 9", "3.14159", "Track 1.25 2.50", ""] {
        assert!(!is_place(text), "{text}");
    }
}
