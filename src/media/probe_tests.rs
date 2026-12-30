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

/// The container's tags win over its sound's; the stream's own language and handler are none; the list keeps its most.
#[test]
fn a_streams_tags_come_after_the_containers() {
    let mut own = tags([("TITLE", "The file's")].into_iter());
    let sound = [
        ("title", "The stream's"),
        ("Artist", "Ann"),
        ("language", "eng"),
        ("handler_name", "SoundHandler"),
    ];
    add_tags(&mut own, sound.into_iter());
    let all: Vec<(&str, &str)> = own.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    assert_eq!(all, [("artist", "Ann"), ("title", "The file's")]);
    let many: Vec<(String, String)> = (0..2 * MAX_TAGS).map(|n| (format!("k{n}"), "v".to_string())).collect();
    add_tags(&mut own, many.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    assert_eq!(own.len(), MAX_TAGS);
}
