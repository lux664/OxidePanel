//! Power plan values through the elevated helper, for a PC where Windows
//! denies the UI process the write (UI side of `Request::SetPowerSetting`).
//!
//! The page writes locally first, as it always did. Only when Windows
//! answers "access denied" does it send the typed request here, and only for
//! a value on the helper's allowlist
//! ([`op_proto::POWER_SETTING_ALLOWLIST`]): anything else keeps the old
//! behaviour (a message). The helper checks the allowlist, the setting's own
//! range and the conflict guard again.
//!
//! The journal entry keeps the helper's ids, so History's Undo and Redo go
//! back through the helper. Texts here name the setting only.

use std::sync::Arc;

use crate::helper::{Failure, HelperSession};
use op_core::{ChangeOp, NewChange, Scope, Value};
use op_proto::{
    Guid, HelperError, PowerSettingId, PowerSource, Reply, Request, Snapshot, WriteRecord,
    allowed_power_setting,
};
use op_win::power::{AREA_POWER, AcDc, PlanId, PowerSetting};

/// The helper's identity for a page setting.
fn setting_id(setting: PowerSetting) -> PowerSettingId {
    PowerSettingId {
        subgroup: Guid::from_u128(setting.subgroup()),
        setting: Guid::from_u128(setting.guid()),
    }
}

/// The request for changing `setting` on `plan` from `current` to `new`, if
/// the helper could write it: the setting is on its allowlist, exactly one
/// of the two values changes, and it is within the allowed range. `None`
/// otherwise (the page then keeps today's behaviour).
pub(crate) fn request_for(
    plan: PlanId,
    setting: PowerSetting,
    current: AcDc,
    new: AcDc,
) -> Option<Request> {
    let id = setting_id(setting);
    let allowed = allowed_power_setting(&id)?;
    let (source, value, expected_current) = match (current.ac != new.ac, current.dc != new.dc) {
        (true, false) => (PowerSource::Ac, new.ac, current.ac),
        (false, true) => (PowerSource::Dc, new.dc, current.dc),
        _ => return None,
    };
    (value <= allowed.max).then_some(Request::SetPowerSetting {
        scheme: Guid::from_u128(plan.0),
        setting: id,
        source,
        value,
        expected_current,
    })
}

/// True if, after a denied write, the value the owner chose is already in
/// effect on the side that was to change (so the helper has nothing left to
/// do and would only answer "changed since read").
pub(crate) fn in_effect(now: AcDc, current: AcDc, new: AcDc) -> bool {
    (current.ac != new.ac && now.ac == new.ac) || (current.dc != new.dc && now.dc == new.dc)
}

/// What a confirmed change came back with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sent {
    pub before: u32,
    pub after: u32,
}

/// Sends `request` through `session` and reads the reply. **Blocking**: off
/// the UI thread. The session may start the helper (one prompt); the helper
/// journal id goes to the current [`crate::helper::capture`].
pub(crate) fn send(session: &Arc<HelperSession>, request: Request) -> Result<Sent, Failure> {
    match session.send(request)? {
        Reply::Applied {
            before: Snapshot::PowerValue(before),
            after: Snapshot::PowerValue(after),
            ..
        } => Ok(Sent { before, after }),
        _ => Err(Failure::Unsupported(
            "The administrator helper answered something unexpected, so the page now shows what \
             is set."
                .into(),
        )),
    }
}

/// The History line, worded as the change service words the same change
/// when the UI process writes it.
pub(crate) fn description(setting: PowerSetting, before: AcDc, new: AcDc) -> String {
    let title = setting.title();
    match (before.ac != new.ac, before.dc != new.dc) {
        (true, false) => format!("{title} (plugged in): {}", setting.label(new.ac)),
        (false, true) => format!("{title} (on battery): {}", setting.label(new.dc)),
        _ if new.ac == new.dc => format!("{title}: {}", setting.label(new.ac)),
        _ => format!(
            "{title}: {} plugged in, {} on battery",
            setting.label(new.ac),
            setting.label(new.dc)
        ),
    }
}

/// The journal key the change service uses for the same setting.
fn key(plan: PlanId, setting: PowerSetting) -> String {
    format!("setting:{plan}:{}", setting.id())
}

/// The UI journal entry for a confirmed change. Undo and redo go through the
/// helper by the ids stored with it; the ops only name what changed.
pub(crate) fn new_change(
    plan: PlanId,
    setting: PowerSetting,
    before: AcDc,
    new: AcDc,
) -> NewChange {
    NewChange::reversible(
        description(setting, before, new),
        vec![ChangeOp {
            area: AREA_POWER.to_string(),
            key: key(plan, setting),
            scope: Scope::Machine,
            before: Value::Text(before.encode()),
            after: Value::Text(new.encode()),
        }],
    )
}

/// The ops for a change that may have been made but was not confirmed.
pub(crate) fn unsettled_ops(plan: PlanId, setting: PowerSetting) -> Vec<ChangeOp> {
    crate::helper::setting_ops(AREA_POWER, [key(plan, setting)])
}

/// Said when the helper cannot use its undo history. It states possible
/// causes, not a fact: the helper sends no reason.
pub(crate) const HISTORY_UNUSABLE: &str = "The administrator helper could not use its undo \
    history, so nothing was changed. Its private folder may be readable by other accounts, or \
    its records may be damaged; repairing the installation fixes both.";

/// OxidePanel's wording for the answers where the generic sentence is not
/// right: an unusable history is described as a possibility. `None`: use the
/// generic sentence (a conflict, a refusal with its reason, a declined
/// prompt and the rest are worded by [`crate::helper`]).
pub(crate) fn failure_text(f: &Failure) -> Option<String> {
    match f {
        Failure::Refused(HelperError::JournalUnavailable {
            record: WriteRecord::NotRecorded | WriteRecord::Aborted { .. },
        }) => Some(HISTORY_UNUSABLE.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_setting_is_on_the_helpers_allowlist_with_room_for_its_values() {
        for s in PowerSetting::ALL {
            let id = setting_id(s);
            let allowed = allowed_power_setting(&id)
                .unwrap_or_else(|| panic!("{} is not on the helper's allowlist", s.id()));
            for (v, _) in s.options(&[]) {
                assert!(
                    v <= allowed.max,
                    "{} offers {v}, the helper allows 0..={}",
                    s.id(),
                    allowed.max
                );
            }
        }
    }

    #[test]
    fn a_request_carries_one_source_and_what_the_page_saw() {
        let plan = PlanId::BALANCED;
        let cur = AcDc { ac: 600, dc: 300 };
        let Some(Request::SetPowerSetting {
            scheme,
            setting,
            source,
            value,
            expected_current,
        }) = request_for(plan, PowerSetting::Sleep, cur, AcDc { ac: 1200, dc: 300 })
        else {
            panic!("a request");
        };
        assert_eq!(scheme, Guid::from_u128(plan.0));
        assert_eq!(setting, setting_id(PowerSetting::Sleep));
        assert_eq!(
            (source, value, expected_current),
            (PowerSource::Ac, 1200, 600)
        );
        let Some(Request::SetPowerSetting {
            source,
            value,
            expected_current,
            ..
        }) = request_for(plan, PowerSetting::Sleep, cur, AcDc { ac: 600, dc: 0 })
        else {
            panic!("a request");
        };
        assert_eq!((source, value, expected_current), (PowerSource::Dc, 0, 300));
        // Nothing changes, or both values change: no single request.
        assert!(request_for(plan, PowerSetting::Sleep, cur, cur).is_none());
        assert!(request_for(plan, PowerSetting::Sleep, cur, AcDc::both(5)).is_none());
        // Above the helper's range for that setting: not sent.
        assert!(
            request_for(
                plan,
                PowerSetting::UsbSuspend,
                AcDc::both(0),
                AcDc { ac: 2, dc: 0 }
            )
            .is_none()
        );
    }

    #[test]
    fn a_denial_after_the_value_took_effect_is_a_later_step() {
        let cur = AcDc { ac: 600, dc: 300 };
        let new = AcDc { ac: 1200, dc: 300 };
        assert!(in_effect(new, cur, new), "the change is in effect");
        assert!(!in_effect(cur, cur, new), "nothing was written");
        assert!(
            in_effect(AcDc { ac: 1200, dc: 900 }, cur, new),
            "ac is the side that changed"
        );
    }

    #[test]
    fn the_history_line_reads_like_the_services() {
        let s = PowerSetting::Sleep;
        let b = AcDc { ac: 600, dc: 300 };
        assert!(
            description(s, b, AcDc { ac: 1200, dc: 300 }).contains("plugged in"),
            "{}",
            description(s, b, AcDc { ac: 1200, dc: 300 })
        );
        assert!(description(s, b, AcDc { ac: 600, dc: 0 }).contains("on battery"));
        assert!(
            failure_text(&Failure::Declined).is_none(),
            "other answers use the generic sentence"
        );
    }
}
