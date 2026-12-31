//! Cases the simulation found in the code it was written for, each cut down to what matters.

use crate::{
    run,
    server::Trouble,
    world::{Edit, Field, Step, Wait},
};

fn edit_in(tab: u8, device: u8, edit: Edit) -> Step {
    Step::Edit { device, tab, edit }
}

fn edit(device: u8, edit: Edit) -> Step {
    edit_in(0, device, edit)
}

fn let_happen(device: u8, tab: u8, what: Wait, events: u8) -> Step {
    Step::Run {
        device,
        tab,
        what,
        events,
    }
}

fn catch_up(device: u8, tab: u8) -> Step {
    Step::CatchUp { device, tab }
}

fn break_connection(device: u8, lost: u8) -> Step {
    Step::Disconnect { device, tab: 0, lost }
}

/// Device 0 has made a list, and device 1 has joined it.
pub fn shared_list() -> Vec<Step> {
    vec![
        edit(0, Edit::AddList),
        catch_up(0, 0),
        catch_up(1, 0),
        Step::Join { device: 1, list: 0 },
        catch_up(1, 0),
    ]
}

#[track_caller]
fn passes(steps: &[Step]) {
    if let Err(e) = run(2, steps) {
        panic!("{e}");
    }
}

#[track_caller]
fn passes_on_shared_list(steps: &[Step]) {
    passes(&[&shared_list(), steps].concat());
}

#[test]
fn a_list_deleted_before_it_was_registered_leaves_the_queue() {
    passes(&[
        let_happen(0, 0, Wait::Load, 1),
        edit(0, Edit::AddList),
        edit(0, Edit::DeleteList(0)),
    ]);
}

#[test]
fn a_late_frame_does_not_put_a_deleted_item_back() {
    passes(&[
        edit(0, Edit::AddList),
        edit(0, Edit::AddItem(0)),
        edit(0, Edit::DeleteItem(0)),
    ]);
}

#[test]
fn a_list_deleted_elsewhere_takes_its_token_and_unsent_changes_along() {
    passes_on_shared_list(&[
        break_connection(1, 0),
        edit(1, Edit::AddItem(0)),
        edit(0, Edit::DeleteList(0)),
        catch_up(0, 0),
    ]);
}

#[test]
fn items_at_the_same_position_have_one_order() {
    passes(&[
        Step::OpenTab(0),
        edit_in(1, 0, Edit::AddList),
        catch_up(0, 0),
        edit_in(0, 0, Edit::AddItem(0)),
        edit_in(1, 0, Edit::AddItem(0)),
        catch_up(0, 1),
    ]);
}

#[test]
fn a_tab_that_is_behind_does_not_leave_old_rows_under_a_new_cursor() {
    passes_on_shared_list(&[
        Step::OpenTab(0),
        catch_up(0, 1),
        edit_in(1, 0, Edit::AddItem(0)),
        catch_up(0, 1),
        catch_up(0, 0),
        edit_in(1, 0, Edit::Set(0, Field::Title)),
        catch_up(0, 1),
        edit(0, Edit::Set(0, Field::Notes)),
        let_happen(0, 0, Wait::Disk, 1),
        edit_in(1, 0, Edit::AddItem(0)),
        catch_up(0, 1),
    ]);
}

#[test]
fn a_reload_that_interrupts_saving_does_not_skip_changes() {
    passes_on_shared_list(&[
        edit(1, Edit::AddItem(0)),
        catch_up(1, 0),
        let_happen(0, 0, Wait::Frame, 1),
        Step::Reload {
            device: 0,
            tab: 0,
            saved: 0,
        },
    ]);
}

#[test]
fn an_edit_of_a_deleted_list_in_a_closed_tab_is_dropped() {
    passes_on_shared_list(&[
        Step::OpenTab(1),
        edit(0, Edit::DeleteList(0)),
        let_happen(1, 1, Wait::Load, 1),
        edit_in(1, 1, Edit::AddItem(0)),
        Step::CloseTab { device: 1, tab: 1 },
    ]);
}

#[test]
fn a_change_is_stored_before_it_leaves_the_stored_queue() {
    passes(&[
        edit(0, Edit::AddList),
        edit(0, Edit::AddItem(0)),
        Step::OpenTab(0),
        catch_up(0, 1),
        edit(0, Edit::DeleteItem(0)),
    ]);
}

#[test]
fn an_edit_that_arrives_before_its_item_is_sent_again() {
    passes_on_shared_list(&[
        edit(0, Edit::AddItem(0)),
        edit(0, Edit::Set(0, Field::Title)),
        break_connection(0, 1),
        let_happen(0, 0, Wait::Connect, 1),
        let_happen(0, 0, Wait::ServerReads, 3),
        let_happen(0, 0, Wait::Frame, 1),
        Step::LoseRequest { device: 0, tab: 0 },
        let_happen(0, 0, Wait::Frame, 1),
    ]);
}

#[test]
fn a_snapshot_removes_items_only_another_tab_had_stored() {
    passes_on_shared_list(&[
        edit(1, Edit::AddItem(0)),
        edit(0, Edit::AddList),
        Step::OpenTab(0),
        let_happen(1, 0, Wait::ServerReads, 1),
        Step::Compact { days: 31 },
        edit(1, Edit::DeleteItem(0)),
        catch_up(0, 1),
        let_happen(1, 0, Wait::ServerReads, 3),
        Step::CloseTab { device: 0, tab: 1 },
    ]);
}

#[test]
fn a_change_made_while_a_device_reconnects_reaches_it() {
    passes_on_shared_list(&[
        break_connection(1, 0),
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::Request, 1),
        edit(0, Edit::AddItem(0)),
        catch_up(0, 0),
    ]);
}

#[test]
fn a_change_that_overtakes_the_first_snapshot_is_kept() {
    passes(&[
        edit(0, Edit::AddList),
        catch_up(0, 0),
        catch_up(1, 0),
        Step::Join { device: 1, list: 0 },
        Step::LoseRequest { device: 1, tab: 0 },
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::ServerReads, 1),
        let_happen(1, 0, Wait::Frame, 1),
        let_happen(1, 0, Wait::Request, 1),
        edit(0, Edit::AddItem(0)),
        catch_up(0, 0),
        let_happen(1, 0, Wait::Frame, 1),
    ]);
}

#[test]
fn a_first_snapshot_from_before_a_deletion_does_not_bring_the_item_back() {
    passes(&[
        edit(0, Edit::AddList),
        edit(0, Edit::AddItem(0)),
        catch_up(0, 0),
        catch_up(1, 0),
        Step::Join { device: 1, list: 0 },
        Step::LoseRequest { device: 1, tab: 0 },
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::ServerReads, 1),
        let_happen(1, 0, Wait::Frame, 1),
        let_happen(1, 0, Wait::Request, 1),
        edit(0, Edit::DeleteItem(0)),
        catch_up(0, 0),
        let_happen(1, 0, Wait::Frame, 1),
        let_happen(1, 0, Wait::Answer, 1),
    ]);
}

#[test]
fn an_edit_of_an_item_missing_from_the_snapshot_does_not_keep_it() {
    passes_on_shared_list(&[
        edit(0, Edit::AddItem(0)),
        catch_up(0, 0),
        catch_up(1, 0),
        Step::Offline(1),
        edit(0, Edit::DeleteItem(0)),
        catch_up(0, 0),
        Step::Compact { days: 31 },
        Step::Online(1),
        edit(1, Edit::Set(0, Field::Title)),
    ]);
}

#[test]
fn an_add_in_the_journal_outlasts_the_row_it_wrote() {
    passes_on_shared_list(&[
        Step::OpenTab(0),
        catch_up(0, 1),
        edit_in(1, 0, Edit::AddItem(0)),
        let_happen(0, 1, Wait::ServerReads, 2),
        catch_up(1, 0),
        edit(1, Edit::DeleteItem(0)),
        Step::CloseTab { device: 0, tab: 1 },
    ]);
}

#[test]
fn an_older_row_put_back_while_a_tab_starts_is_noticed() {
    passes_on_shared_list(&[
        Step::OpenTab(0),
        catch_up(0, 1),
        edit(0, Edit::RenameList(0)),
        edit_in(1, 0, Edit::RenameList(0)),
        catch_up(0, 1),
        Step::Reload {
            device: 0,
            tab: 1,
            saved: 0,
        },
        Step::Reload {
            device: 0,
            tab: 0,
            saved: 1,
        },
        catch_up(0, 1),
    ]);
}

#[test]
fn a_list_deleted_while_a_device_reconnects_is_dropped() {
    passes_on_shared_list(&[
        break_connection(1, 0),
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::Timer, 1),
        let_happen(1, 0, Wait::Request, 1),
        edit(0, Edit::DeleteList(0)),
    ]);
}

#[test]
fn a_late_echo_does_not_take_a_newer_edit_out_of_the_queue() {
    passes_on_shared_list(&[
        edit(1, Edit::AddItem(0)),
        catch_up(1, 0),
        break_connection(1, 0),
        edit(1, Edit::Set(0, Field::Title)),
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::ServerReads, 1),
        let_happen(1, 0, Wait::Timer, 1),
        edit(1, Edit::Set(0, Field::Title)),
        let_happen(1, 0, Wait::Request, 1),
        let_happen(1, 0, Wait::Frame, 2),
    ]);
}

#[test]
fn an_item_deleted_before_its_echo_arrives_is_gone() {
    passes_on_shared_list(&[
        Step::Online(1),
        edit(1, Edit::AddItem(0)),
        let_happen(1, 0, Wait::ServerReads, 2),
        Step::Compact { days: 31 },
        catch_up(0, 0),
        edit(0, Edit::DeleteItem(0)),
        catch_up(0, 0),
    ]);
}

#[test]
fn an_answer_from_before_a_deletion_does_not_bring_the_item_back() {
    passes_on_shared_list(&[
        edit(0, Edit::AddItem(0)),
        catch_up(0, 0),
        Step::Online(1),
        let_happen(1, 0, Wait::Request, 1),
        edit(0, Edit::DeleteItem(0)),
        catch_up(0, 0),
        let_happen(1, 0, Wait::Frame, 2),
        let_happen(1, 0, Wait::Answer, 1),
    ]);
}

#[test]
fn an_add_sent_again_after_the_deletion_is_answered_with_it() {
    passes_on_shared_list(&[
        break_connection(1, 0),
        edit(1, Edit::AddItem(0)),
        let_happen(1, 0, Wait::Timer, 1),
        let_happen(1, 0, Wait::Request, 1),
        Step::LoseRequest { device: 1, tab: 0 },
        catch_up(0, 0),
        edit(0, Edit::DeleteItem(0)),
        catch_up(0, 0),
    ]);
}

#[test]
fn an_edit_refused_with_a_revoked_token_goes_out_with_the_next_one() {
    passes_on_shared_list(&[
        Step::Join { device: 1, list: 0 },
        catch_up(1, 0),
        break_connection(1, 0),
        Step::Revoke { device: 1, list: 0 },
        edit(1, Edit::AddItem(0)),
    ]);
}

#[test]
fn an_edit_logged_before_and_after_its_items_add_survives_compaction() {
    passes_on_shared_list(&[
        Step::Offline(0),
        edit(1, Edit::AddItem(0)),
        edit(1, Edit::Set(0, Field::Title)),
        break_connection(1, 1),
        let_happen(1, 0, Wait::Connect, 1),
        let_happen(1, 0, Wait::ServerReads, 3),
        catch_up(1, 0),
        edit(1, Edit::AddItem(0)),
        catch_up(1, 0),
        Step::Compact { days: 1 },
    ]);
}

#[test]
fn edits_outlast_an_error_that_is_no_verdict_on_them() {
    for trouble in [
        Trouble::Database,
        Trouble::Proxy(400),
        Trouble::Proxy(403),
        Trouble::Proxy(410),
        Trouble::Proxy(413),
    ] {
        let ask = [Wait::Timer, Wait::Request, Wait::Answer].map(|what| let_happen(1, 0, what, 1));
        let steps = [
            vec![
                break_connection(1, 0),
                Step::Trouble(trouble),
                edit(1, Edit::AddItem(0)),
                edit(1, Edit::Set(0, Field::Title)),
            ],
            [ask.clone(), ask.clone(), ask].concat(),
            vec![
                Step::Reload {
                    device: 1,
                    tab: 0,
                    saved: 9,
                },
                Step::Recover,
            ],
        ];
        passes_on_shared_list(&steps.concat());
    }
}

#[test]
fn a_refused_change_does_not_take_the_others_along() {
    passes_on_shared_list(&[
        break_connection(1, 0),
        edit(1, Edit::AddItem(0)),
        edit(1, Edit::Set(0, Field::Title)),
        edit(1, Edit::Unacceptable(0)),
        edit(1, Edit::Set(0, Field::Notes)),
    ]);
}

#[test]
fn a_tab_closed_while_it_searches_leaves_no_item_that_another_tab_deleted() {
    passes(&[
        edit(0, Edit::AddList),
        Step::Trouble(Trouble::Database),
        edit(0, Edit::Unacceptable(0)),
        edit(0, Edit::AddItem(0)),
        edit(0, Edit::AddList),
        let_happen(0, 0, Wait::Load, 1),
        Step::OpenTab(0),
        catch_up(0, 1),
        edit(0, Edit::DeleteItem(0)),
    ]);
}

#[test]
fn a_tab_with_a_slow_answer_leaves_no_item_that_another_tab_deleted() {
    passes(&[
        edit(0, Edit::AddList),
        let_happen(0, 0, Wait::Load, 1),
        let_happen(0, 0, Wait::Request, 1),
        let_happen(0, 0, Wait::Answer, 1),
        edit(0, Edit::AddItem(0)),
        let_happen(0, 0, Wait::Disk, 3),
        Step::OpenTab(0),
        catch_up(0, 1),
        edit_in(1, 0, Edit::DeleteItem(0)),
        catch_up(0, 1),
        let_happen(0, 0, Wait::Request, 1),
        let_happen(0, 0, Wait::Answer, 1),
        let_happen(0, 0, Wait::Disk, 3),
        Step::Reload {
            device: 0,
            tab: 0,
            saved: 3,
        },
    ]);
}
