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

use super::spread_times;

#[test]
fn times_are_the_middles_of_equal_shares() {
    assert_eq!(spread_times(0, 1000, 4), [125, 375, 625, 875]);
    assert_eq!(spread_times(60_000, 60_010, 1), [60_005]);
    // fewer where the part has not so many milliseconds
    assert_eq!(spread_times(5, 7, 6), [5, 6]);
    let far = spread_times(0, u64::MAX, 64);
    assert_eq!(far.len(), 64);
    assert!(far.windows(2).all(|pair| pair[0] < pair[1]));
}
