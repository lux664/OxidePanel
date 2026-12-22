//! The object pages use: read the prior value, write, describe the change for
//! the journal. Plus the undo applier.

use super::{AcDc, PlanId, PowerError, PowerMachineWrite, PowerRead, PowerSetting, PowerUserWrite};
use op_core::{ApplyError, ChangeApplier, ChangeOp, NewChange, Scope, Value};
use std::sync::Arc;

/// Journal area of power changes. Keys: `plan`, `setting:<plan guid>:<id>`,
/// `hibernate`, `fast-startup`.
pub const AREA_POWER: &str = "system.power";

// Note on `Scope`: plan and setting writes run in the UI process (the
// research found a standard user may make them), but the state is
// machine-wide, so the journal records `Scope::Machine`, as the page guide's
// own power example does.

fn os(e: crate::Error) -> PowerError {
    PowerError::Os(e)
}

/// Reads before it writes, so every change comes back with its undo data.
#[derive(Clone)]
pub struct PowerService {
    read: Arc<dyn PowerRead>,
    user: Arc<dyn PowerUserWrite>,
    machine: Arc<dyn PowerMachineWrite>,
}

impl PowerService {
    pub fn new(
        read: Arc<dyn PowerRead>,
        user: Arc<dyn PowerUserWrite>,
        machine: Arc<dyn PowerMachineWrite>,
    ) -> PowerService {
        PowerService {
            read,
            user,
            machine,
        }
    }

    /// Makes `to` the active plan. `None` if it already is.
    pub fn switch_plan(&self, to: PlanId) -> Result<Option<NewChange>, PowerError> {
        let plans = self.read.plans().map_err(os)?;
        let Some(target) = plans.iter().find(|p| p.id == to) else {
            return Err(PowerError::NotFound(
                "That power plan no longer exists.".into(),
            ));
        };
        let before = self.read.active_plan().map_err(os)?;
        if before == to {
            return Ok(None);
        }
        self.user.set_active_plan(to)?;
        Ok(Some(NewChange::reversible(
            format!("Power plan set to {}", target.name),
            vec![ChangeOp {
                area: AREA_POWER.into(),
                key: "plan".into(),
                scope: Scope::Machine,
                before: Value::Text(before.to_string()),
                after: Value::Text(to.to_string()),
            }],
        )))
    }

    /// Changes one setting of `plan`. Both values are written (so undo can
    /// restore both). `None` if nothing changes.
    pub fn set_setting(
        &self,
        plan: PlanId,
        setting: PowerSetting,
        new: AcDc,
    ) -> Result<Option<NewChange>, PowerError> {
        for v in [new.ac, new.dc] {
            setting.validate(v).map_err(PowerError::Invalid)?;
        }
        // The two processor limits must not cross.
        let other = match setting {
            PowerSetting::MinProcessor => Some(PowerSetting::MaxProcessor),
            PowerSetting::MaxProcessor => Some(PowerSetting::MinProcessor),
            _ => None,
        };
        if let Some(o) = other
            && let Some(ov) = self.read.setting(plan, o).map_err(os)?
        {
            let (min, max) = if setting == PowerSetting::MinProcessor {
                (new, ov)
            } else {
                (ov, new)
            };
            if min.ac > max.ac || min.dc > max.dc {
                return Err(PowerError::Invalid(
                    "The minimum processor speed cannot be above the maximum.".into(),
                ));
            }
        }
        let Some(before) = self.read.setting(plan, setting).map_err(os)? else {
            return Err(PowerError::NotFound(format!(
                "{} is not available on this PC.",
                setting.title()
            )));
        };
        if before == new {
            return Ok(None);
        }
        self.user.write_setting(plan, setting, new)?;
        let title = setting.title();
        let description = match (before.ac != new.ac, before.dc != new.dc) {
            (true, false) => format!("{title} (plugged in): {}", setting.label(new.ac)),
            (false, true) => format!("{title} (on battery): {}", setting.label(new.dc)),
            _ if new.ac == new.dc => format!("{title}: {}", setting.label(new.ac)),
            _ => format!(
                "{title}: {} plugged in, {} on battery",
                setting.label(new.ac),
                setting.label(new.dc)
            ),
        };
        Ok(Some(NewChange::reversible(
            description,
            vec![ChangeOp {
                area: AREA_POWER.into(),
                key: format!("setting:{plan}:{}", setting.id()),
                scope: Scope::Machine,
                before: Value::Text(before.encode()),
                after: Value::Text(new.encode()),
            }],
        )))
    }

    /// Hibernate on or off. Needs the helper: today this is always
    /// [`PowerError::NeedsHelper`].
    pub fn set_hibernate(&self, enabled: bool) -> Result<Option<NewChange>, PowerError> {
        let current = self.read.capabilities().map_err(os)?.hibernate;
        if current == enabled {
            return Ok(None);
        }
        self.machine.set_hibernate(enabled, current)?;
        Ok(Some(NewChange::reversible(
            format!("Hibernate turned {}", if enabled { "on" } else { "off" }),
            vec![ChangeOp {
                area: AREA_POWER.into(),
                key: "hibernate".into(),
                scope: Scope::Machine,
                before: Value::Bool(current),
                after: Value::Bool(enabled),
            }],
        )))
    }

    /// Fast Startup on or off. Needs the helper.
    pub fn set_fast_startup(&self, enabled: bool) -> Result<Option<NewChange>, PowerError> {
        let Some(current) = self.read.fast_startup().map_err(os)? else {
            return Err(PowerError::NotFound(
                "Fast Startup is not available on this PC.".into(),
            ));
        };
        if current == enabled {
            return Ok(None);
        }
        self.machine.set_fast_startup(enabled, current)?;
        Ok(Some(NewChange::reversible(
            format!("Fast Startup turned {}", if enabled { "on" } else { "off" }),
            vec![ChangeOp {
                area: AREA_POWER.into(),
                key: "fast-startup".into(),
                scope: Scope::Machine,
                before: Value::Bool(current),
                after: Value::Bool(enabled),
            }],
        )))
    }
}

/// Undoes power changes: puts the saved value back if the setting is still as
/// the change left it. Keys are parsed and validated; only the curated
/// settings are accepted.
pub struct PowerApplier {
    service: PowerService,
}

impl PowerApplier {
    pub fn new(
        read: Arc<dyn PowerRead>,
        user: Arc<dyn PowerUserWrite>,
        machine: Arc<dyn PowerMachineWrite>,
    ) -> PowerApplier {
        PowerApplier {
            service: PowerService::new(read, user, machine),
        }
    }
}

fn text(v: &Value) -> Result<&str, ApplyError> {
    match v {
        Value::Text(s) => Ok(s),
        _ => Err(ApplyError::Invalid("saved value".into())),
    }
}

fn boolean(v: &Value) -> Result<bool, ApplyError> {
    match v {
        Value::Bool(b) => Ok(*b),
        _ => Err(ApplyError::Invalid("saved value".into())),
    }
}

fn failed(e: PowerError) -> ApplyError {
    ApplyError::Failed(e.to_string())
}

impl ChangeApplier for PowerApplier {
    fn apply(&mut self, op: &ChangeOp) -> Result<(), ApplyError> {
        let s = &self.service;
        match op.key.as_str() {
            "plan" => {
                let before = PlanId::parse(text(&op.before)?)
                    .ok_or_else(|| ApplyError::Invalid("saved plan".into()))?;
                let target = PlanId::parse(text(&op.after)?)
                    .ok_or_else(|| ApplyError::Invalid("saved plan".into()))?;
                let current = s
                    .read
                    .active_plan()
                    .map_err(|e| ApplyError::Failed(e.to_string()))?;
                if current != before {
                    return Err(ApplyError::Conflict(
                        "the power plan was changed since".into(),
                    ));
                }
                s.user.set_active_plan(target).map_err(failed)
            }
            "hibernate" => {
                let (before, target) = (boolean(&op.before)?, boolean(&op.after)?);
                s.machine.set_hibernate(target, before).map_err(failed)
            }
            "fast-startup" => {
                let (before, target) = (boolean(&op.before)?, boolean(&op.after)?);
                s.machine.set_fast_startup(target, before).map_err(failed)
            }
            key => {
                let rest = key
                    .strip_prefix("setting:")
                    .ok_or_else(|| ApplyError::Invalid(format!("power key {key:?}")))?;
                let (plan, id) = rest
                    .split_once(':')
                    .ok_or_else(|| ApplyError::Invalid(format!("power key {key:?}")))?;
                let plan = PlanId::parse(plan)
                    .ok_or_else(|| ApplyError::Invalid("power plan in key".into()))?;
                let setting = PowerSetting::from_id(id)
                    .ok_or_else(|| ApplyError::Invalid(format!("power setting {id:?}")))?;
                let before = AcDc::decode(text(&op.before)?)
                    .ok_or_else(|| ApplyError::Invalid("saved value".into()))?;
                let target = AcDc::decode(text(&op.after)?)
                    .ok_or_else(|| ApplyError::Invalid("saved value".into()))?;
                let current = s
                    .read
                    .setting(plan, setting)
                    .map_err(|e| ApplyError::Failed(e.to_string()))?;
                if current != Some(before) {
                    return Err(ApplyError::Conflict(format!(
                        "{} was changed since",
                        setting.title()
                    )));
                }
                for v in [target.ac, target.dc] {
                    setting.validate(v).map_err(ApplyError::Invalid)?;
                }
                s.user.write_setting(plan, setting, target).map_err(failed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::FakePower;
    use super::super::fake::CUSTOM_PLAN;
    use super::*;

    fn svc() -> (PowerService, FakePower) {
        let f = FakePower::with_fixture();
        (
            PowerService::new(
                Arc::new(f.clone()),
                Arc::new(f.clone()),
                Arc::new(f.clone()),
            ),
            f,
        )
    }

    fn applier(f: &FakePower) -> PowerApplier {
        PowerApplier::new(
            Arc::new(f.clone()),
            Arc::new(f.clone()),
            Arc::new(f.clone()),
        )
    }

    #[test]
    fn switching_plans_records_the_previous_one_and_undoes() {
        let (s, f) = svc();
        let c = s.switch_plan(PlanId::HIGH_PERFORMANCE).unwrap().unwrap();
        assert_eq!(f.active(), PlanId::HIGH_PERFORMANCE);
        assert!(c.description.contains("High performance"));
        assert_eq!(c.ops[0].before, Value::Text(PlanId::BALANCED.to_string()));
        assert_eq!(c.ops[0].scope, Scope::Machine);
        applier(&f).apply(&c.ops[0].inverse()).unwrap();
        assert_eq!(f.active(), PlanId::BALANCED);
        assert_eq!(f.log().len(), 2);
    }

    #[test]
    fn switching_to_the_active_plan_or_a_missing_one() {
        let (s, f) = svc();
        assert!(s.switch_plan(PlanId::BALANCED).unwrap().is_none());
        assert!(f.log().is_empty());
        assert!(matches!(
            s.switch_plan(PlanId(42)),
            Err(PowerError::NotFound(_))
        ));
    }

    #[test]
    fn undo_reports_a_plan_deleted_meanwhile() {
        let (s, f) = svc();
        // Switch away from the custom plan so undo has to go back to it.
        s.switch_plan(CUSTOM_PLAN).unwrap();
        let c = s.switch_plan(PlanId::POWER_SAVER).unwrap().unwrap();
        f.remove_plan(CUSTOM_PLAN);
        let err = applier(&f).apply(&c.ops[0].inverse()).unwrap_err();
        assert!(matches!(err, ApplyError::Failed(m) if m.contains("no longer exists")));
        assert_eq!(f.active(), PlanId::POWER_SAVER);
    }

    #[test]
    fn undo_conflicts_if_someone_switched_plans_since() {
        let (s, f) = svc();
        let c = s.switch_plan(PlanId::POWER_SAVER).unwrap().unwrap();
        s.switch_plan(PlanId::HIGH_PERFORMANCE).unwrap();
        assert!(matches!(
            applier(&f).apply(&c.ops[0].inverse()),
            Err(ApplyError::Conflict(_))
        ));
    }

    #[test]
    fn changing_a_timeout_captures_both_values_for_undo() {
        let (s, f) = svc();
        let c = s
            .set_setting(
                PlanId::BALANCED,
                PowerSetting::DisplayOff,
                AcDc { ac: 900, dc: 600 },
            )
            .unwrap()
            .unwrap();
        assert!(c.description.contains("plugged in"));
        assert!(c.description.contains("15 minutes"));
        assert_eq!(
            f.value(PlanId::BALANCED, PowerSetting::DisplayOff),
            Some(AcDc { ac: 900, dc: 600 })
        );
        assert_eq!(c.ops[0].before, Value::Text("300,600".into()));
        applier(&f).apply(&c.ops[0].inverse()).unwrap();
        assert_eq!(
            f.value(PlanId::BALANCED, PowerSetting::DisplayOff),
            Some(AcDc { ac: 300, dc: 600 })
        );
    }

    #[test]
    fn descriptions_say_which_side_changed() {
        let (s, _) = svc();
        let c = s
            .set_setting(
                PlanId::BALANCED,
                PowerSetting::Sleep,
                AcDc { ac: 0, dc: 300 },
            )
            .unwrap()
            .unwrap();
        assert!(c.description.contains("on battery"));
        let c = s
            .set_setting(PlanId::BALANCED, PowerSetting::Sleep, AcDc::both(600))
            .unwrap()
            .unwrap();
        assert_eq!(c.description, "Put the computer to sleep after: 10 minutes");
        let c = s
            .set_setting(
                PlanId::BALANCED,
                PowerSetting::Sleep,
                AcDc { ac: 120, dc: 60 },
            )
            .unwrap()
            .unwrap();
        assert!(c.description.contains("plugged in") && c.description.contains("on battery"));
    }

    #[test]
    fn an_unchanged_value_writes_nothing() {
        let (s, f) = svc();
        let cur = f.value(PlanId::BALANCED, PowerSetting::Sleep).unwrap();
        assert!(
            s.set_setting(PlanId::BALANCED, PowerSetting::Sleep, cur)
                .unwrap()
                .is_none()
        );
        assert!(f.log().is_empty());
    }

    #[test]
    fn settings_a_pc_does_not_have_are_not_found() {
        let (s, _) = svc();
        assert!(matches!(
            s.set_setting(PlanId::BALANCED, PowerSetting::PcieLinkState, AcDc::both(1)),
            Err(PowerError::NotFound(_))
        ));
    }

    #[test]
    fn invalid_values_are_rejected_before_any_write() {
        let (s, f) = svc();
        for (setting, v) in [
            (PowerSetting::LidClose, 9),
            (PowerSetting::MaxProcessor, 150),
            (PowerSetting::DisplayOff, u32::MAX),
        ] {
            assert!(matches!(
                s.set_setting(PlanId::BALANCED, setting, AcDc::both(v)),
                Err(PowerError::Invalid(_))
            ));
        }
        assert!(f.log().is_empty());
    }

    #[test]
    fn processor_minimum_cannot_pass_the_maximum() {
        let (s, f) = svc();
        // Max is 100/100, min 100/5: lowering max below min is refused.
        let e = s
            .set_setting(
                PlanId::BALANCED,
                PowerSetting::MaxProcessor,
                AcDc { ac: 50, dc: 100 },
            )
            .unwrap_err();
        assert!(matches!(e, PowerError::Invalid(_)));
        // Lower the minimum first, then the maximum may follow.
        s.set_setting(
            PlanId::BALANCED,
            PowerSetting::MinProcessor,
            AcDc { ac: 10, dc: 5 },
        )
        .unwrap();
        s.set_setting(
            PlanId::BALANCED,
            PowerSetting::MaxProcessor,
            AcDc { ac: 50, dc: 100 },
        )
        .unwrap();
        assert_eq!(f.log().len(), 2);
    }

    #[test]
    fn undo_refuses_when_the_setting_changed_since() {
        let (s, f) = svc();
        let c = s
            .set_setting(PlanId::BALANCED, PowerSetting::Sleep, AcDc::both(600))
            .unwrap()
            .unwrap();
        s.set_setting(PlanId::BALANCED, PowerSetting::Sleep, AcDc::both(900))
            .unwrap();
        assert!(matches!(
            applier(&f).apply(&c.ops[0].inverse()),
            Err(ApplyError::Conflict(_))
        ));
        assert_eq!(
            f.value(PlanId::BALANCED, PowerSetting::Sleep),
            Some(AcDc::both(900))
        );
    }

    #[test]
    fn the_applier_rejects_keys_that_are_not_curated_settings() {
        let (_, f) = svc();
        let mut a = applier(&f);
        let mut op = ChangeOp {
            area: AREA_POWER.into(),
            key: "setting:381b4222-f694-41f0-9685-ff5bb260df2e:require-password".into(),
            scope: Scope::Machine,
            before: Value::Text("1,1".into()),
            after: Value::Text("0,0".into()),
        };
        assert!(matches!(a.apply(&op), Err(ApplyError::Invalid(_))));
        for key in [
            "",
            "setting:",
            "setting:nope:sleep",
            "other",
            "setting:381b4222-f694-41f0-9685-ff5bb260df2e",
        ] {
            op.key = key.into();
            assert!(
                matches!(a.apply(&op), Err(ApplyError::Invalid(_))),
                "{key:?}"
            );
        }
        assert!(f.log().is_empty());
    }

    #[test]
    fn hibernate_and_fast_startup_need_the_helper_today() {
        let (s, f) = svc();
        let e = s.set_hibernate(false).unwrap_err();
        assert!(e.needs_admin());
        assert!(matches!(
            e,
            PowerError::NeedsHelper(r)
                if *r == super::super::PowerHelperRequest::SetHibernation {
                    enabled: false,
                    expected_current: true
                }
        ));
        assert!(s.set_fast_startup(false).unwrap_err().needs_admin());
        assert!(s.set_hibernate(true).unwrap().is_none(), "already on");
        assert!(f.log().is_empty());
    }

    #[test]
    fn with_the_helper_connected_machine_changes_are_journalled_and_undoable() {
        let (s, f) = svc();
        f.set_helper_connected(true);
        let c = s.set_fast_startup(false).unwrap().unwrap();
        assert_eq!(c.ops[0].before, Value::Bool(true));
        applier(&f).apply(&c.ops[0].inverse()).unwrap();
        assert_eq!(f.fast_startup().unwrap(), Some(true));
        let c = s.set_hibernate(false).unwrap().unwrap();
        assert!(!f.hibernate_enabled());
        applier(&f).apply(&c.ops[0].inverse()).unwrap();
        assert!(f.hibernate_enabled());
    }
}
