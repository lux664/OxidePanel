//! Display plans: the full target geometry of every display, the pure
//! planner that turns a [`DisplayChange`] into one, the layout rules Windows
//! enforces, and a text encoding for the undo journal.

use super::{DisplayChange, DisplayError, DisplayId, Orientation};

/// The target geometry of one display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    pub id: DisplayId,
    /// Size in the orientation below.
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub orientation: Orientation,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
}

impl PlanEntry {
    fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }
}

/// The complete target geometry of the desktop.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DisplayPlan {
    pub entries: Vec<PlanEntry>,
}

impl DisplayPlan {
    pub fn get(&self, id: &DisplayId) -> Option<&PlanEntry> {
        self.entries.iter().find(|e| &e.id == id)
    }

    /// Whether `other` has the same geometry (order does not matter).
    pub fn same_geometry(&self, other: &DisplayPlan) -> bool {
        self.entries.len() == other.entries.len()
            && self.entries.iter().all(|e| other.get(&e.id) == Some(e))
    }
}

/// The first pair of displays whose rectangles overlap.
pub(super) fn overlaps(p: &DisplayPlan) -> Option<(DisplayId, DisplayId)> {
    for (i, a) in p.entries.iter().enumerate() {
        for b in &p.entries[i + 1..] {
            if a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom() {
                return Some((a.id.clone(), b.id.clone()));
            }
        }
    }
    None
}

/// Whether two rectangles share an edge segment of positive length.
fn touch(a: &PlanEntry, b: &PlanEntry) -> bool {
    let vertical_overlap = a.y < b.bottom() && b.y < a.bottom();
    let horizontal_overlap = a.x < b.right() && b.x < a.right();
    ((a.right() == b.x || b.right() == a.x) && vertical_overlap)
        || ((a.bottom() == b.y || b.bottom() == a.y) && horizontal_overlap)
}

/// The rules Windows enforces: sizes above zero, exactly one primary at
/// (0, 0), no overlaps, and every display touching the rest so the desktop
/// is one connected area.
pub fn validate_plan(p: &DisplayPlan) -> Result<(), DisplayError> {
    let bad = |m: &str| Err(DisplayError::Invalid(m.into()));
    if p.entries.is_empty() {
        return bad("there are no displays");
    }
    if p.entries.iter().any(|e| e.width == 0 || e.height == 0) {
        return bad("a display would have no size");
    }
    let primaries: Vec<_> = p.entries.iter().filter(|e| e.primary).collect();
    if primaries.len() != 1 {
        return bad("exactly one display must be the main display");
    }
    if (primaries[0].x, primaries[0].y) != (0, 0) {
        return bad("the main display must sit at the origin");
    }
    if overlaps(p).is_some() {
        return bad("displays would overlap");
    }
    // Connectivity by flood fill from the primary.
    let n = p.entries.len();
    let mut seen = vec![false; n];
    let start = p.entries.iter().position(|e| e.primary).unwrap_or(0);
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(i) = stack.pop() {
        for j in 0..n {
            if !seen[j] && touch(&p.entries[i], &p.entries[j]) {
                seen[j] = true;
                stack.push(j);
            }
        }
    }
    if seen.iter().any(|s| !s) {
        return bad("every display must touch another one");
    }
    Ok(())
}

/// Plans `change` on top of `current`. Pure: no system calls.
///
/// When a display changes size, the displays at or beyond its old right or
/// bottom edge move by the difference so edges keep touching; the whole
/// arrangement is then shifted so the main display is at (0, 0).
pub fn plan_change(
    current: &DisplayPlan,
    change: &DisplayChange,
) -> Result<DisplayPlan, DisplayError> {
    let mut p = current.clone();
    let id = match change {
        DisplayChange::SetMode { id, .. }
        | DisplayChange::SetOrientation { id, .. }
        | DisplayChange::SetPrimary { id }
        | DisplayChange::SetPosition { id, .. } => id,
    };
    let ix = p
        .entries
        .iter()
        .position(|e| &e.id == id)
        .ok_or_else(|| DisplayError::Gone(id.clone()))?;

    match change {
        DisplayChange::SetMode { mode, .. } => {
            let e = &p.entries[ix];
            let (w, h) = if e.orientation.is_portrait() {
                (mode.height, mode.width)
            } else {
                (mode.width, mode.height)
            };
            if (w, h, mode.refresh_hz) == (e.width, e.height, e.refresh_hz) {
                return Err(DisplayError::NoChange);
            }
            if w == 0 || h == 0 || mode.refresh_hz == 0 {
                return Err(DisplayError::Invalid("not a display mode".into()));
            }
            resize(&mut p, ix, w, h);
            p.entries[ix].refresh_hz = mode.refresh_hz;
        }
        DisplayChange::SetOrientation { orientation, .. } => {
            let e = &p.entries[ix];
            if e.orientation == *orientation {
                return Err(DisplayError::NoChange);
            }
            let (w, h) = if e.orientation.is_portrait() != orientation.is_portrait() {
                (e.height, e.width)
            } else {
                (e.width, e.height)
            };
            resize(&mut p, ix, w, h);
            p.entries[ix].orientation = *orientation;
        }
        DisplayChange::SetPrimary { .. } => {
            if p.entries[ix].primary {
                return Err(DisplayError::NoChange);
            }
            for e in &mut p.entries {
                e.primary = false;
            }
            p.entries[ix].primary = true;
        }
        DisplayChange::SetPosition { x, y, .. } => {
            let e = &mut p.entries[ix];
            if e.primary {
                return Err(DisplayError::Invalid(
                    "move the other displays instead of the main one".into(),
                ));
            }
            if (e.x, e.y) == (*x, *y) {
                return Err(DisplayError::NoChange);
            }
            e.x = *x;
            e.y = *y;
        }
    }
    normalise(&mut p);
    validate_plan(&p)?;
    Ok(p)
}

/// Resizes display `ix` keeping its top-left corner, and moves the displays
/// at or beyond its old right and bottom edges by the difference.
fn resize(p: &mut DisplayPlan, ix: usize, w: u32, h: u32) {
    let (old_right, old_bottom) = (p.entries[ix].right(), p.entries[ix].bottom());
    let dw = w as i32 - p.entries[ix].width as i32;
    let dh = h as i32 - p.entries[ix].height as i32;
    for (i, e) in p.entries.iter_mut().enumerate() {
        if i == ix {
            continue;
        }
        if e.x >= old_right {
            e.x += dw;
        }
        if e.y >= old_bottom {
            e.y += dh;
        }
    }
    p.entries[ix].width = w;
    p.entries[ix].height = h;
}

/// Shifts everything so the main display is at (0, 0).
fn normalise(p: &mut DisplayPlan) {
    if let Some(m) = p.entries.iter().find(|e| e.primary) {
        let (dx, dy) = (m.x, m.y);
        for e in &mut p.entries {
            e.x -= dx;
            e.y -= dy;
        }
    }
}

// --- Journal text ---------------------------------------------------------

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => o.push_str("%25"),
            '|' => o.push_str("%7C"),
            ';' => o.push_str("%3B"),
            c => o.push(c),
        }
    }
    o
}

fn unesc(s: &str) -> String {
    s.replace("%7C", "|")
        .replace("%3B", ";")
        .replace("%25", "%")
}

impl DisplayPlan {
    /// A compact text form for the undo journal (`Value::Text`).
    pub fn encode(&self) -> String {
        self.entries
            .iter()
            .map(|e| {
                format!(
                    "{}|{}|{}|{}|{}|{}|{}|{}",
                    esc(&e.id.0),
                    e.width,
                    e.height,
                    e.refresh_hz,
                    e.orientation.to_gdi(),
                    e.x,
                    e.y,
                    u8::from(e.primary)
                )
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Parses [`DisplayPlan::encode`] output; `None` if anything is off.
    pub fn decode(s: &str) -> Option<DisplayPlan> {
        let mut entries = Vec::new();
        for part in s.split(';').filter(|p| !p.is_empty()) {
            let f: Vec<&str> = part.split('|').collect();
            if f.len() != 8 {
                return None;
            }
            entries.push(PlanEntry {
                id: DisplayId(unesc(f[0])),
                width: f[1].parse().ok()?,
                height: f[2].parse().ok()?,
                refresh_hz: f[3].parse().ok()?,
                orientation: Orientation::from_gdi(f[4].parse().ok()?)?,
                x: f[5].parse().ok()?,
                y: f[6].parse().ok()?,
                primary: match f[7] {
                    "1" => true,
                    "0" => false,
                    _ => return None,
                },
            });
        }
        (!entries.is_empty()).then_some(DisplayPlan { entries })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Mode;
    use super::*;

    pub(crate) fn id(s: &str) -> DisplayId {
        DisplayId(s.into())
    }

    /// The shape of the owner's desk, with invented ids: a 2560x1440 main
    /// display and a 1920x1080 one to its left, 182 px lower (negative x).
    pub(crate) fn desk() -> DisplayPlan {
        DisplayPlan {
            entries: vec![
                PlanEntry {
                    id: id("A"),
                    width: 2560,
                    height: 1440,
                    refresh_hz: 240,
                    orientation: Orientation::Landscape,
                    x: 0,
                    y: 0,
                    primary: true,
                },
                PlanEntry {
                    id: id("B"),
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60,
                    orientation: Orientation::Landscape,
                    x: -1920,
                    y: 182,
                    primary: false,
                },
            ],
        }
    }

    fn mode(w: u32, h: u32, hz: u32) -> Mode {
        Mode {
            width: w,
            height: h,
            refresh_hz: hz,
        }
    }

    #[test]
    fn the_desk_is_valid() {
        validate_plan(&desk()).unwrap();
    }

    #[test]
    fn rules_reject_bad_layouts() {
        let mut p = desk();
        p.entries[1].x = -1000; // overlaps A
        assert!(
            matches!(validate_plan(&p), Err(DisplayError::Invalid(m)) if m.contains("overlap"))
        );
        let mut p = desk();
        p.entries[1].x = -2000; // a gap
        assert!(matches!(validate_plan(&p), Err(DisplayError::Invalid(m)) if m.contains("touch")));
        let mut p = desk();
        p.entries[1].primary = true;
        assert!(validate_plan(&p).is_err(), "two main displays");
        let mut p = desk();
        p.entries[0].x = 5;
        assert!(validate_plan(&p).is_err(), "main not at origin");
        // A corner touch is not an edge touch.
        let mut p = desk();
        p.entries[1].y = 1440;
        p.entries[1].x = -1920;
        assert!(validate_plan(&p).is_err());
        // Diagonal-free stacking is fine.
        let mut p = desk();
        p.entries[1].x = 200;
        p.entries[1].y = 1440;
        validate_plan(&p).unwrap();
    }

    #[test]
    fn mode_change_keeps_edges_touching_when_the_left_display_shrinks() {
        let p = plan_change(
            &desk(),
            &DisplayChange::SetMode {
                id: id("B"),
                mode: mode(1280, 720, 60),
            },
        )
        .unwrap();
        let b = p.get(&id("B")).unwrap();
        assert_eq!((b.width, b.height, b.x, b.y), (1280, 720, -1280, 182));
        let a = p.get(&id("A")).unwrap();
        assert_eq!((a.x, a.y), (0, 0), "the main display stays at the origin");
    }

    #[test]
    fn mode_change_on_the_main_display_moves_the_ones_to_its_right() {
        // Put B on the right instead.
        let mut d = desk();
        d.entries[1].x = 2560;
        d.entries[1].y = 100;
        let p = plan_change(
            &d,
            &DisplayChange::SetMode {
                id: id("A"),
                mode: mode(1920, 1080, 144),
            },
        )
        .unwrap();
        let (a, b) = (p.get(&id("A")).unwrap(), p.get(&id("B")).unwrap());
        assert_eq!((a.width, a.height, a.refresh_hz), (1920, 1080, 144));
        assert_eq!(b.x, 1920, "followed the shrinking edge");
        assert_eq!(b.y, 100);
        validate_plan(&p).unwrap();
    }

    #[test]
    fn rotating_the_left_display_keeps_it_touching_the_main_one() {
        let p = plan_change(
            &desk(),
            &DisplayChange::SetOrientation {
                id: id("B"),
                orientation: Orientation::Portrait,
            },
        )
        .unwrap();
        let (a, b) = (p.get(&id("A")).unwrap(), p.get(&id("B")).unwrap());
        assert_eq!((b.width, b.height), (1080, 1920));
        assert_eq!(
            b.x + b.width as i32,
            a.x,
            "B's right edge meets A's left edge"
        );
        assert_eq!((a.x, b.x), (0, -1080));
        // Rotating back restores the original numbers exactly.
        let back = plan_change(
            &p,
            &DisplayChange::SetOrientation {
                id: id("B"),
                orientation: Orientation::Landscape,
            },
        )
        .unwrap();
        assert_eq!(back.get(&id("B")).unwrap().width, 1920);
        validate_plan(&back).unwrap();
    }

    #[test]
    fn flipping_without_changing_axis_keeps_the_size() {
        let p = plan_change(
            &desk(),
            &DisplayChange::SetOrientation {
                id: id("B"),
                orientation: Orientation::LandscapeFlipped,
            },
        )
        .unwrap();
        let b = p.get(&id("B")).unwrap();
        assert_eq!((b.width, b.height), (1920, 1080));
    }

    #[test]
    fn a_portrait_display_takes_landscape_modes_swapped() {
        let mut d = desk();
        d.entries[1].orientation = Orientation::Portrait;
        d.entries[1].width = 1080;
        d.entries[1].height = 1920;
        d.entries[1].x = -1080;
        let p = plan_change(
            &d,
            &DisplayChange::SetMode {
                id: id("B"),
                mode: mode(1920, 1080, 75),
            },
        )
        .unwrap();
        let b = p.get(&id("B")).unwrap();
        assert_eq!((b.width, b.height, b.refresh_hz), (1080, 1920, 75));
    }

    #[test]
    fn making_the_left_display_primary_renumbers_the_desktop() {
        let p = plan_change(&desk(), &DisplayChange::SetPrimary { id: id("B") }).unwrap();
        let (a, b) = (p.get(&id("A")).unwrap(), p.get(&id("B")).unwrap());
        assert!(b.primary && !a.primary);
        assert_eq!((b.x, b.y), (0, 0));
        assert_eq!((a.x, a.y), (1920, -182));
        validate_plan(&p).unwrap();
    }

    #[test]
    fn position_changes_are_checked() {
        let p = plan_change(
            &desk(),
            &DisplayChange::SetPosition {
                id: id("B"),
                x: -1920,
                y: 0,
            },
        )
        .unwrap();
        assert_eq!(p.get(&id("B")).unwrap().y, 0);
        assert!(matches!(
            plan_change(
                &desk(),
                &DisplayChange::SetPosition {
                    id: id("B"),
                    x: -100,
                    y: 0
                }
            ),
            Err(DisplayError::Invalid(_))
        ));
        assert!(matches!(
            plan_change(
                &desk(),
                &DisplayChange::SetPosition {
                    id: id("A"),
                    x: 5,
                    y: 5
                }
            ),
            Err(DisplayError::Invalid(_))
        ));
    }

    #[test]
    fn no_op_and_unknown_requests_are_reported() {
        assert_eq!(
            plan_change(
                &desk(),
                &DisplayChange::SetMode {
                    id: id("A"),
                    mode: mode(2560, 1440, 240)
                }
            ),
            Err(DisplayError::NoChange)
        );
        assert_eq!(
            plan_change(&desk(), &DisplayChange::SetPrimary { id: id("A") }),
            Err(DisplayError::NoChange)
        );
        assert_eq!(
            plan_change(&desk(), &DisplayChange::SetPrimary { id: id("Z") }),
            Err(DisplayError::Gone(id("Z")))
        );
        assert!(matches!(
            plan_change(
                &desk(),
                &DisplayChange::SetMode {
                    id: id("A"),
                    mode: mode(0, 0, 60)
                }
            ),
            Err(DisplayError::Invalid(_))
        ));
    }

    #[test]
    fn encoding_round_trips_and_survives_odd_ids() {
        let mut p = desk();
        p.entries[1].id = id(r"\\?\DISPLAY#X|Y;Z%#{guid}");
        let s = p.encode();
        assert_eq!(DisplayPlan::decode(&s), Some(p));
        assert_eq!(DisplayPlan::decode(""), None);
        assert_eq!(DisplayPlan::decode("a|1|2"), None);
        assert_eq!(
            DisplayPlan::decode("a|1|2|60|9|0|0|1"),
            None,
            "orientation 9"
        );
        assert_eq!(
            DisplayPlan::decode("a|1|2|60|0|0|0|2"),
            None,
            "primary flag 2"
        );
    }

    #[test]
    fn same_geometry_ignores_order() {
        let a = desk();
        let mut b = desk();
        b.entries.reverse();
        assert!(a.same_geometry(&b));
        b.entries[0].x -= 1;
        assert!(!a.same_geometry(&b));
    }
}
