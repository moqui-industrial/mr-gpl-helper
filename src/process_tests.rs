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

/// Asked of a process of its own, since it is the process that changes.
#[test]
fn a_helper_leaves_no_core_and_is_closed_to_others() {
    const CHILD: &str = "MOQUI_GPL_HELPER_TEST_CLOSED";
    if std::env::var_os(CHILD).is_some() {
        println!("missing {:?}", super::close_memory());
        let core = rustix::process::getrlimit(rustix::process::Resource::Core);
        println!("core {:?}", core.current);
        #[cfg(target_os = "linux")]
        println!("is {:?}", rustix::process::dumpable_behavior().unwrap());
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "process::tests::a_helper_leaves_no_core_and_is_closed_to_others",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let said = String::from_utf8(output.stdout).unwrap();
    assert!(said.contains("missing []") && said.contains("core Some(0)"), "{said}");
    assert!(!cfg!(target_os = "linux") || said.contains("is NotDumpable"), "{said}");
}
