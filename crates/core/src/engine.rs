// Copyright (C) 2026 EncidXVII
// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-frame interaction logic: laser pointer, keyboard typing, grab/scale.
//! Rules: hover never clicks, trigger clicks, A/X right-clicks, grip only grabs, locked panels ignore grip.
//! A held panel keeps the spot you grabbed under the laser and turns to face you, level; it never copies the
//! twist of the wrist, unless it is set to a free angle (then it turns with the laser as you grabbed it). Let go of
//! it next to your other hand and it stays on that hand. The watch is the exception: the other hand can move it, but
//! it stays on its wrist and keeps its turn there, so it still reads like a watch.
//! `step` does not allocate as long as `out` has spare capacity (reserve ~64).
use crate::keyboard::{self, Keyboard};
use crate::math::{Pose, Quat, Vec3};
use crate::panel::{
    ATTACH_REACH_M, Anchor, Anchors, HEAD, Hand, MAX_WIDTH_M, MIN_WIDTH_M, Panel, Source, level_facing,
};

/// Ray movement (uv) that turns a press into a drag.
pub const DRAG_UV: f32 = 0.01;
/// A second click this close in time and space reuses the first point (laser jitter).
pub const DOUBLE_CLICK_UV: f32 = 0.02;
pub const DOUBLE_CLICK_MS: u64 = 400;
pub const LONG_PRESS_MS: u64 = 600;
pub const MENU_DOUBLE_TAP_MS: u64 = 400;
pub const KEY_REPEAT_DELAY_MS: u64 = 500;
pub const KEY_REPEAT_INTERVAL_MS: u64 = 33;
pub const STICK_DEADZONE: f32 = 0.2;
/// The overlay takes a hand's stick from the game only while it leans less than this: a game that keeps its
/// last stick value when it loses the stick would otherwise keep turning or walking.
pub const STICK_REST: f32 = 0.15;
pub const SCROLL_NOTCHES_PER_S: f32 = 12.0;
/// Drag to scroll: one wheel notch per this much of the panel's height the laser moves.
pub const DRAG_SCROLL_UV: f32 = 0.03;
pub const PUSH_PULL_M_PER_S: f32 = 1.5;
/// Grip + stick left/right resizes the held panel, at full tilt by this share of its width per second.
pub const RESIZE_PER_S: f32 = 0.8;
/// A grabbed panel turns to face you over about this long instead of snapping.
const FACE_EASE_S: f32 = 0.08;
const MIN_GRAB_DISTANCE_M: f32 = 0.1;
/// Laser smoothing: hand turns slower than this per frame are smoothed (tremor, tracking noise); faster ones
/// pass straight through, so aiming never lags.
pub const SMOOTH_FULL_RAD: f32 = 0.02;
/// Smoothing weight for the steadiest hand (share of the new ray taken each frame).
pub const SMOOTH_MIN: f32 = 0.25;
/// Window pop-out: grip a monitor panel and yank toward yourself this far, this straight, this fast.
pub const POP_OUT_PULL_M: f32 = 0.2;
pub const POP_OUT_LATERAL_M: f32 = 0.1;
pub const POP_OUT_WINDOW_MS: u64 = 800;

#[derive(Clone, Copy, Debug, Default)]
pub struct HandInput {
    /// Pointer pose; the laser runs along its forward (-Z).
    pub pose: Pose,
    pub tracked: bool,
    pub trigger: bool,
    pub grip: bool,
    pub menu: bool,
    /// A/X (the lower half of the trackpad on wands): right click where the laser points.
    pub right_click: bool,
    pub stick: [f32; 2],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInput {
    pub now_ms: u64,
    /// Indexed by `Hand::index()`.
    pub hands: [HandInput; 2],
    /// Headset pose (for head-locked panels).
    pub head: Pose,
}

impl FrameInput {
    /// Left hand, right hand, head.
    pub fn anchors(&self) -> Anchors {
        [self.hands[0].pose, self.hands[1].pose, self.head]
    }

    /// This input as the overlay sees it: controls it has not taken from the game read as at rest.
    pub fn claimed(&self, claims: [Claims; 2]) -> Self {
        let mut seen = *self;
        for (h, c) in seen.hands.iter_mut().zip(claims) {
            if !c.point {
                h.grip = false;
                h.trigger &= c.click;
            }
            if !c.stick {
                h.stick = [0.0; 2];
            }
            if !c.right {
                h.right_click = false;
            }
        }
        seen
    }
}

/// Which of a hand's controls the overlay takes from the game; the rest (and the menu button) stay shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Claims {
    /// Trigger and grip: on any panel, and while pressing or holding one.
    pub point: bool,
    /// The trigger alone, seen but not taken: on the overlay's own panels (watch, menu, toolbar, keyboard) it clicks
    /// even while the game keeps the grip because it is held, as by a fist in VRChat. Not on a screen or window, where
    /// using something held in the game would click the desktop behind it.
    pub click: bool,
    /// Stick: on a screen or window (it scrolls), and while holding a panel (it pushes, pulls and resizes).
    pub stick: bool,
    /// A/X: on a screen or window, and while a right click is held.
    pub right: bool,
}

impl Claims {
    /// Next frame's claims, from what the overlay `want`s and the hand's latest (unclaimed) input. A group of
    /// controls changes hands only while it is let go, so the game never sees a held button or a leaning stick
    /// freeze: what the overlay wants it takes once let go, and what it no longer wants it keeps until let go.
    pub fn settle(self, want: Claims, last: &HandInput) -> Claims {
        let step = |held: bool, want: bool, rest: bool| if held { want || !rest } else { want && rest };
        let [x, y] = last.stick;
        Claims {
            point: step(self.point, want.point, !last.trigger && !last.grip),
            click: step(self.click, want.click, !last.trigger),
            stick: step(self.stick, want.stick, x.hypot(y) < STICK_REST),
            right: step(self.right, want.right, !last.right_click),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// Laser over a panel. `cursor`: this hand owns the OS cursor and should move it.
    Hover {
        hand: Hand,
        panel: u32,
        uv: [f32; 2],
        cursor: bool,
    },
    Mouse {
        panel: u32,
        uv: [f32; 2],
        button: MouseButton,
        down: bool,
    },
    Scroll {
        panel: u32,
        uv: [f32; 2],
        notches: i32,
    },
    Key {
        scancode: u16,
        down: bool,
    },
    Moved {
        panel: u32,
    },
    Haptic {
        hand: Hand,
    },
    /// Grip-and-yank on a monitor panel: the window under `uv` should become its own panel. The monitor panel is
    /// already back where it was; the app creates the window panel and calls `start_grab` to keep it in hand.
    PopOut {
        hand: Hand,
        panel: u32,
        uv: [f32; 2],
    },
    /// The keyboard's Chat key: toggle "send to VRChat chatbox".
    ChatToggle,
    /// Left menu button double-tapped: hide or show screens, windows and keyboard (as in XSOverlay).
    HideToggle,
    /// The keyboard's language key: switch to the next input language.
    NextLanguage,
}

#[derive(Clone, Copy, Debug, Default)]
enum Press {
    #[default]
    Idle,
    Pending {
        panel: u32,
        uv: [f32; 2],
        t0: u64,
        /// Moving it scrolls instead of dragging (drag to scroll, on a screen or window).
        scrolls: bool,
        /// Held still past the long press (with hold-to-right-click on): letting go right-clicks, moving still
        /// drags.
        long: bool,
    },
    /// Drag to scroll: the page follows the laser, the cursor stays where the press began.
    Scrolling {
        panel: u32,
        at: [f32; 2],
        v: f32,
        acc: f32,
    },
    Dragging {
        panel: u32,
        uv: [f32; 2],
    },
    Key {
        sc: u16,
        mods: u8,
        next_repeat: u64,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct HandState {
    prev: HandInput,
    press: Press,
    last_click: Option<(u32, [f32; 2], u64)>,
    scroll: f32,
    menu_tap: Option<u64>,
    /// The kind of panel the laser hit this frame.
    on: Option<Source>,
    /// Right button held on this panel, at this point.
    right: Option<(u32, [f32; 2])>,
    /// Smoothed laser ray.
    ray: Option<Pose>,
}

#[derive(Clone, Copy, Debug, Default)]
enum Grab {
    #[default]
    Idle,
    One {
        hand: Hand,
        panel: u32,
        /// The grabbed spot on the panel, which stays under the laser.
        uv: [f32; 2],
        /// How far along the laser that spot is (the stick pushes and pulls it).
        reach: f32,
        /// The panel is next to the other hand (letting go attaches it there).
        near: bool,
        /// The panel's turn relative to the laser, which a free-angle panel keeps.
        turn: Quat,
        popout: Option<PopOutWatch>,
    },
    Two {
        panel: u32,
        mid0: Vec3,
        len0: f32,
        pos0: Vec3,
        width0: f32,
    },
}

/// Watches the first moments of a monitor-panel grab for the pop-out yank.
#[derive(Clone, Copy, Debug)]
struct PopOutWatch {
    t0: u64,
    hand0: Vec3,
    toward_user: Vec3,
    uv: [f32; 2],
    world0: Pose,
}

#[derive(Debug, Default)]
pub struct Engine {
    pub panels: Vec<Panel>,
    /// Laser smoothing off: the ray follows the controller exactly.
    pub raw_laser: bool,
    /// Holding the trigger still right-clicks (for controllers without a free button).
    pub hold_right_click: bool,
    /// Trigger-drag on a screen or window scrolls it, like a touchscreen (as OVR Toolkit's touchscreen mode).
    pub drag_scroll: bool,
    keyboard: Keyboard,
    hands: [HandState; 2],
    grab: Grab,
    last_ms: Option<u64>,
    mouse_hand: Hand,
}

impl Engine {
    pub fn new(panels: Vec<Panel>) -> Self {
        Self { panels, hold_right_click: true, ..Self::default() }
    }

    pub fn keyboard(&self) -> &Keyboard {
        &self.keyboard
    }

    /// Each hand's (smoothed) laser ray as last stepped.
    pub fn rays(&self) -> [Option<Pose>; 2] {
        [self.hands[0].ray, self.hands[1].ray]
    }

    /// The hand is using the overlay: laser on a panel, a press or drag in progress, or holding a panel.
    /// The app gives such a hand's input to the overlay alone so the game never sees it.
    pub fn engaged(&self, hand: Hand) -> bool {
        let st = &self.hands[hand.index()];
        let holding = match self.grab {
            Grab::One { hand: h, .. } => h == hand,
            Grab::Two { .. } => true,
            Grab::Idle => false,
        };
        st.on.is_some() || holding || st.right.is_some() || !matches!(st.press, Press::Idle)
    }

    /// The controls this hand uses on what it points at or holds (see `Claims`); everything else, such as the
    /// stick over the keyboard, stays the game's.
    pub fn wants(&self, hand: Hand) -> Claims {
        let st = &self.hands[hand.index()];
        let screen = matches!(st.on, Some(Source::Monitor(_) | Source::Window(_)));
        let holds = matches!(self.grab, Grab::One { hand: h, .. } if h == hand);
        Claims {
            point: self.engaged(hand),
            click: st.on.is_some() && !screen,
            stick: screen || holds,
            right: screen || st.right.is_some(),
        }
    }

    pub fn grabbed(&self) -> Option<u32> {
        match self.grab {
            Grab::Idle => None,
            Grab::One { panel, .. } | Grab::Two { panel, .. } => Some(panel),
        }
    }

    /// Puts `panel` in `hand` as if just gripped (used after a pop-out creates a window panel).
    pub fn start_grab(&mut self, hand: Hand, panel: u32, poses: &Anchors) {
        if let Some(i) = self.index_of(panel) {
            let world = self.panels[i].world_pose(poses);
            let reach = (world.pos - poses[hand.index()].pos).length();
            let turn = self.ray(hand, poses).rot.conjugate() * world.rot;
            self.grab = Grab::One { hand, panel, uv: [0.5, 0.5], reach, near: false, turn, popout: None };
        }
    }

    fn ray(&self, hand: Hand, poses: &Anchors) -> Pose {
        self.hands[hand.index()].ray.unwrap_or(poses[hand.index()])
    }

    pub fn step(&mut self, input: &FrameInput, out: &mut Vec<Event>) {
        let dt = self.last_ms.map_or(0.0, |t| input.now_ms.saturating_sub(t) as f32 / 1000.0);
        self.last_ms = Some(input.now_ms);
        let poses = input.anchors();
        for hand in Hand::BOTH {
            let raw = input.hands[hand.index()].pose;
            let st = &mut self.hands[hand.index()];
            st.ray = Some(match st.ray {
                Some(prev) if !self.raw_laser => smooth(prev, raw),
                _ => raw,
            });
        }
        for hand in Hand::BOTH {
            self.step_grip(hand, input, &poses, out);
        }
        self.update_grab(input, &poses, dt, out);
        for hand in Hand::BOTH {
            self.step_pointer(hand, input, &poses, dt, out);
        }
        for hand in Hand::BOTH {
            self.hands[hand.index()].prev = input.hands[hand.index()];
        }
    }

    /// Nearest visible panel under this hand's (smoothed) laser. A hand never points at panels attached to itself,
    /// and the laser passes through the notification banner (only to read) and through a screen faded out because the
    /// head is right at it: nobody would see what stops the laser short of the watch.
    fn hit(&self, hand: Hand, poses: &Anchors) -> Option<(usize, [f32; 2])> {
        let ray = self.hands[hand.index()].ray.unwrap_or(poses[hand.index()]);
        let mut best: Option<(usize, f32, [f32; 2])> = None;
        for (i, p) in self.panels.iter().enumerate() {
            if !p.shown() || p.anchor == Anchor::Hand(hand) || p.source == Source::Banner {
                continue;
            }
            let world = p.world_pose(poses);
            if let Some((t, uv)) = p.hit(world, ray)
                && best.is_none_or(|b| t < b.1)
                && (p.source == Source::Toolbar || p.near_fade(world, poses[2].pos) > 0.0)
            {
                best = Some((i, t, uv));
            }
        }
        best.map(|(i, _, uv)| (i, uv))
    }

    fn index_of(&self, id: u32) -> Option<usize> {
        self.panels.iter().position(|p| p.id == id)
    }

    fn step_grip(&mut self, hand: Hand, input: &FrameInput, poses: &Anchors, out: &mut Vec<Event>) {
        let cur = input.hands[hand.index()];
        let prev = self.hands[hand.index()].prev;
        if cur.grip && !prev.grip && cur.tracked {
            let Some((i, uv)) = self.hit(hand, poses) else { return };
            let p = self.panels[i];
            if p.locked {
                return;
            }
            let world = p.world_pose(poses);
            match self.grab {
                Grab::Idle => {
                    let ray = poses[hand.index()];
                    let popout = matches!(p.source, Source::Monitor(_)).then_some(PopOutWatch {
                        t0: input.now_ms,
                        hand0: ray.pos,
                        toward_user: -ray.forward(),
                        uv,
                        world0: world,
                    });
                    let spot = world.transform_point(p.local_point(uv));
                    let laser = self.ray(hand, poses);
                    let reach = (spot - laser.pos).length().max(MIN_GRAB_DISTANCE_M);
                    let turn = laser.rot.conjugate() * world.rot;
                    self.grab = Grab::One { hand, panel: p.id, uv, reach, near: false, turn, popout };
                }
                Grab::One { hand: other, panel, .. } if panel == p.id && other != hand => {
                    let (a, b) = (poses[0].pos, poses[1].pos);
                    self.grab = Grab::Two {
                        panel,
                        mid0: (a + b) * 0.5,
                        len0: (b - a).length().max(1e-3),
                        pos0: world.pos,
                        width0: p.width_m,
                    };
                }
                _ => return,
            }
            out.push(Event::Haptic { hand });
        } else if !cur.grip && prev.grip {
            match self.grab {
                Grab::One { hand: h, panel, .. } if h == hand => {
                    self.grab = Grab::Idle;
                    self.let_go(hand, panel, poses, out);
                }
                Grab::Two { panel, .. } => {
                    let other = hand.other();
                    self.grab = match self.index_of(panel) {
                        Some(i) => {
                            let (world, laser) = (self.panels[i].world_pose(poses), self.ray(other, poses));
                            Grab::One {
                                hand: other,
                                panel,
                                uv: [0.5, 0.5],
                                reach: (world.pos - laser.pos).length(),
                                near: false,
                                turn: laser.rot.conjugate() * world.rot,
                                popout: None,
                            }
                        }
                        None => Grab::Idle,
                    };
                }
                _ => {}
            }
        }
    }

    /// `hand` let go of `panel`: next to the other hand it goes onto that hand; a panel that was on a hand and
    /// is let go away from it stays in the room.
    fn let_go(&mut self, hand: Hand, panel: u32, poses: &Anchors, out: &mut Vec<Event>) {
        let Some(i) = self.index_of(panel) else { return };
        let p = &mut self.panels[i];
        if p.source == Source::Wrist {
            return;
        }
        let world = p.world_pose(poses);
        let near = |h: Hand| (world.pos - poses[h.index()].pos).length() < ATTACH_REACH_M;
        let other = hand.other();
        if near(other) {
            p.hold_in(other, poses);
            out.push(Event::Moved { panel });
            out.push(Event::Haptic { hand: other });
        } else if let Anchor::Hand(on) = p.anchor
            && !near(on)
        {
            p.anchor = Anchor::World;
            p.set_world_pose(world, poses);
            out.push(Event::Moved { panel });
        }
    }

    fn update_grab(&mut self, input: &FrameInput, poses: &Anchors, dt: f32, out: &mut Vec<Event>) {
        let Some(id) = self.grabbed() else { return };
        let Some(i) = self.index_of(id) else {
            self.grab = Grab::Idle;
            return;
        };
        let rays = self.rays();
        let eye = poses[HEAD].pos;
        let ease = 1.0 - (-dt / FACE_EASE_S).exp();
        let p = &mut self.panels[i];
        let world = p.world_pose(poses);
        match &mut self.grab {
            Grab::Idle => return,
            Grab::One { hand, uv, reach, near, turn, popout, .. } => {
                if let Some(w) = *popout {
                    let d = poses[hand.index()].pos - w.hand0;
                    let along = d.dot(w.toward_user);
                    let lateral = (d - w.toward_user * along).length();
                    if input.now_ms.saturating_sub(w.t0) > POP_OUT_WINDOW_MS || lateral > POP_OUT_LATERAL_M {
                        *popout = None;
                    } else if along >= POP_OUT_PULL_M {
                        let (hand, uv) = (*hand, w.uv);
                        p.set_world_pose(w.world0, poses);
                        self.grab = Grab::Idle;
                        out.push(Event::Moved { panel: id });
                        out.push(Event::PopOut { hand, panel: id, uv });
                        out.push(Event::Haptic { hand });
                        return;
                    }
                }
                // Stick up/down pushes and pulls, left/right resizes: whichever way it leans further.
                let watch = p.source == Source::Wrist;
                let [x, y] = input.hands[hand.index()].stick;
                if y.abs() > STICK_DEADZONE && y.abs() >= x.abs() {
                    *reach = (*reach + y * PUSH_PULL_M_PER_S * dt).max(MIN_GRAB_DISTANCE_M);
                } else if x.abs() > STICK_DEADZONE && !watch {
                    p.width_m = (p.width_m * (x * RESIZE_PER_S * dt).exp()).clamp(MIN_WIDTH_M, MAX_WIDTH_M);
                }
                let ray = rays[hand.index()].unwrap_or(poses[hand.index()]);
                let spot = ray.pos + ray.forward() * *reach;
                // Faces you from its middle (where it was last frame), so a grab near an edge never skews it.
                // The watch and a free-angle panel turn with the laser instead, as they were grabbed: tilt the
                // watch on its wrist by turning the hand that holds it.
                let rot = if watch || p.free_turn {
                    (ray.rot * *turn).normalized()
                } else {
                    turn_toward(world.rot, world.pos - eye, ease)
                };
                let center = spot - rot.rotate(p.local_point(*uv));
                let other = hand.other();
                let close = (center - poses[other.index()].pos).length() < ATTACH_REACH_M;
                if close && !*near {
                    out.push(Event::Haptic { hand: other });
                }
                *near = close;
                p.set_world_pose(Pose::new(center, rot), poses);
            }
            Grab::Two { mid0, len0, pos0, width0, .. } => {
                let (a, b) = (poses[0].pos, poses[1].pos);
                let s = (b - a).length().max(1e-3) / *len0;
                let center = (a + b) * 0.5 + (*pos0 - *mid0) * s;
                p.width_m = (*width0 * s).clamp(MIN_WIDTH_M, MAX_WIDTH_M);
                let rot = if p.free_turn { world.rot } else { turn_toward(world.rot, center - eye, ease) };
                p.set_world_pose(Pose::new(center, rot), poses);
            }
        }
        out.push(Event::Moved { panel: id });
    }

    fn step_pointer(&mut self, hand: Hand, input: &FrameInput, poses: &Anchors, dt: f32, out: &mut Vec<Event>) {
        let i = hand.index();
        let cur = input.hands[i];
        let mut st = self.hands[i];
        let now = input.now_ms;

        if hand == Hand::Left && cur.menu && !st.prev.menu {
            if st.menu_tap.is_some_and(|t| now.saturating_sub(t) <= MENU_DOUBLE_TAP_MS) {
                out.push(Event::HideToggle);
                st.menu_tap = None;
            } else {
                st.menu_tap = Some(now);
            }
        }

        let grabbing = match self.grab {
            Grab::One { hand: h, .. } => h == hand,
            Grab::Two { .. } => true,
            Grab::Idle => false,
        };
        let hit = if cur.tracked && !grabbing {
            self.hit(hand, poses).map(|(idx, uv)| (self.panels[idx].id, self.panels[idx].source, uv))
        } else {
            None
        };
        st.on = hit.map(|h| h.1);
        let trigger_down = cur.trigger && !st.prev.trigger;

        // A/X: the right button, held as long as the button is (so right-drag works too). Screens and windows
        // only; the overlay's own panels have no right click.
        match (st.right, hit) {
            (Some((panel, last)), _) => {
                let uv = hit.filter(|h| h.0 == panel).map_or(last, |h| h.2);
                if cur.right_click && cur.tracked {
                    if uv != last {
                        out.push(Event::Hover { hand, panel, uv, cursor: true });
                    }
                    st.right = Some((panel, uv));
                } else {
                    out.push(Event::Mouse { panel, uv, button: MouseButton::Right, down: false });
                    st.right = None;
                }
            }
            (None, Some((panel, Source::Monitor(_) | Source::Window(_), uv)))
                if cur.right_click && !st.prev.right_click && matches!(st.press, Press::Idle) =>
            {
                self.mouse_hand = hand;
                out.push(Event::Hover { hand, panel, uv, cursor: true });
                out.push(Event::Mouse { panel, uv, button: MouseButton::Right, down: true });
                out.push(Event::Haptic { hand });
                st.right = Some((panel, uv));
            }
            _ => {}
        }

        st.press = match st.press {
            Press::Idle => match hit {
                Some((panel, Source::Keyboard, uv)) => {
                    out.push(Event::Hover { hand, panel, uv, cursor: false });
                    match keyboard::key_at(uv) {
                        Some(key) if trigger_down => {
                            let mods = self.keyboard.press(key.sc, out);
                            out.push(Event::Haptic { hand });
                            Press::Key { sc: key.sc, mods, next_repeat: now + KEY_REPEAT_DELAY_MS }
                        }
                        _ => Press::Idle,
                    }
                }
                Some((panel, source, uv)) if trigger_down => {
                    self.mouse_hand = hand;
                    let scrolls = self.drag_scroll && matches!(source, Source::Monitor(_) | Source::Window(_));
                    Press::Pending { panel, uv, t0: now, scrolls, long: false }
                }
                Some((panel, _, uv)) => {
                    out.push(Event::Hover { hand, panel, uv, cursor: self.mouse_hand == hand });
                    st.scroll = scroll(st.scroll, cur.stick[1], dt, panel, uv, out);
                    Press::Idle
                }
                None => {
                    st.scroll = 0.0;
                    Press::Idle
                }
            },
            Press::Pending { panel, uv: uv0, t0, scrolls, long } => {
                if !cur.trigger && long {
                    // Held still, then let go: a right click where the press began.
                    click(panel, uv0, MouseButton::Right, out);
                    out.push(Event::Haptic { hand });
                    st.last_click = None;
                    Press::Idle
                } else if !cur.trigger {
                    let uv = match st.last_click {
                        Some((p, last, t))
                            if p == panel
                                && now.saturating_sub(t) <= DOUBLE_CLICK_MS
                                && dist(last, uv0) <= DOUBLE_CLICK_UV =>
                        {
                            last
                        }
                        _ => uv0,
                    };
                    click(panel, uv, MouseButton::Left, out);
                    out.push(Event::Haptic { hand });
                    st.last_click = Some((panel, uv, now));
                    Press::Idle
                } else {
                    match hit {
                        Some((p, source, uv)) if p == panel && dist(uv, uv0) <= DRAG_UV => {
                            // A tick says a right click is ready; moving from here still drags. The overlay's own
                            // panels have no right click: there a slow press is a press.
                            let ready = self.hold_right_click
                                && matches!(source, Source::Monitor(_) | Source::Window(_))
                                && now.saturating_sub(t0) >= LONG_PRESS_MS;
                            if ready && !long {
                                out.push(Event::Haptic { hand });
                            }
                            Press::Pending { panel, uv: uv0, t0, scrolls, long: long || ready }
                        }
                        _ if scrolls => Press::Scrolling { panel, at: uv0, v: uv0[1], acc: 0.0 },
                        _ => {
                            let uv = hit.filter(|h| h.0 == panel).map_or(uv0, |h| h.2);
                            out.push(Event::Mouse { panel, uv: uv0, button: MouseButton::Left, down: true });
                            out.push(Event::Hover { hand, panel, uv, cursor: true });
                            Press::Dragging { panel, uv }
                        }
                    }
                }
            }
            Press::Scrolling { panel, at, v, acc } if cur.trigger => {
                let now_v = hit.filter(|h| h.0 == panel).map_or(v, |h| h.2[1]);
                // Pulling the page down shows what is above: the wheel turns up.
                let acc = acc + (now_v - v) / DRAG_SCROLL_UV;
                let n = acc.trunc();
                if n != 0.0 {
                    out.push(Event::Scroll { panel, uv: at, notches: n as i32 });
                }
                Press::Scrolling { panel, at, v: now_v, acc: acc - n }
            }
            Press::Scrolling { .. } => Press::Idle,
            Press::Dragging { panel, uv: last } => {
                let uv = hit.filter(|h| h.0 == panel).map_or(last, |h| h.2);
                if uv != last {
                    out.push(Event::Hover { hand, panel, uv, cursor: true });
                }
                if cur.trigger {
                    Press::Dragging { panel, uv }
                } else {
                    out.push(Event::Mouse { panel, uv, button: MouseButton::Left, down: false });
                    Press::Idle
                }
            }
            Press::Key { sc, mods, .. } if !cur.trigger || !cur.tracked => {
                self.keyboard.release(sc, mods, out);
                Press::Idle
            }
            Press::Key { sc, mods, next_repeat } if keyboard::repeats(sc) && now >= next_repeat => {
                out.push(Event::Key { scancode: keyboard::sent(sc, mods), down: true });
                Press::Key { sc, mods, next_repeat: next_repeat + KEY_REPEAT_INTERVAL_MS }
            }
            held @ Press::Key { .. } => held,
        };
        self.hands[i] = st;
    }
}

/// One easing step of a held panel's turn toward facing the eyes along `away`: the way it faces moves a share
/// `t` of the way there, and it is rebuilt level every step, so it never rolls on the way.
fn turn_toward(rot: Quat, away: Vec3, t: f32) -> Quat {
    let now = rot.rotate(Vec3::new(0.0, 0.0, -1.0));
    let to = away.normalized();
    level_facing(now + (to - now) * t)
}

/// One smoothing step from the last ray toward the raw one: the faster the hand turns, the less smoothing.
fn smooth(prev: Pose, raw: Pose) -> Pose {
    let turn = prev.forward().dot(raw.forward()).clamp(-1.0, 1.0).acos();
    let moved = (raw.pos - prev.pos).length();
    let t = (turn / SMOOTH_FULL_RAD).max(moved / 0.02).clamp(SMOOTH_MIN, 1.0);
    Pose::new(prev.pos + (raw.pos - prev.pos) * t, prev.rot.nlerp(raw.rot, t))
}

fn click(panel: u32, uv: [f32; 2], button: MouseButton, out: &mut Vec<Event>) {
    out.push(Event::Mouse { panel, uv, button, down: true });
    out.push(Event::Mouse { panel, uv, button, down: false });
}

fn scroll(acc: f32, y: f32, dt: f32, panel: u32, uv: [f32; 2], out: &mut Vec<Event>) -> f32 {
    if y.abs() <= STICK_DEADZONE {
        return 0.0;
    }
    let acc = acc + y * SCROLL_NOTCHES_PER_S * dt;
    let n = acc.trunc();
    if n != 0.0 {
        out.push(Event::Scroll { panel, uv, notches: n as i32 });
    }
    acc - n
}

fn dist(a: [f32; 2], b: [f32; 2]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{Quat, Vec3};
    use crate::panel::{Anchor, BANNER_ID};

    #[test]
    fn smoothing_calms_tremor_but_never_lags_real_moves() {
        let base = Pose::aim(Vec3::new(0.0, 1.2, 0.0), Vec3::new(0.0, 1.2, -1.0));
        let wobble = |a: f32| Pose::new(base.pos, base.rot * Quat::from_axis_angle(Vec3::Y, a));
        // Tremor of +-0.3 degrees: the smoothed ray moves much less than the raw one.
        let mut ray = base;
        let mut worst = 0.0f32;
        for i in 0..90 {
            let raw = wobble(if i % 2 == 0 { 0.005 } else { -0.005 });
            ray = smooth(ray, raw);
            worst = worst.max(ray.forward().dot(base.forward()).clamp(-1.0, 1.0).acos());
        }
        assert!(worst < 0.004, "tremor not smoothed: {worst} rad");
        // A real flick (10 degrees in one frame) arrives at once.
        let flick = wobble(0.17);
        let after = smooth(base, flick);
        assert!(after.forward().dot(flick.forward()) > 0.9999, "flick lagged");
    }

    const EYE: Vec3 = Vec3::new(0.0, 1.6, 0.0);

    fn frame(now_ms: u64, hands: [HandInput; 2]) -> FrameInput {
        FrameInput { now_ms, hands, head: Pose::new(EYE, Quat::IDENTITY) }
    }

    fn hand_at(pos: Vec3, at: Vec3) -> HandInput {
        HandInput { pose: Pose::aim(pos, at), tracked: true, ..HandInput::default() }
    }

    fn screen() -> Engine {
        let pose = Pose::new(Vec3::new(0.0, 1.4, -1.0), Quat::IDENTITY);
        let mut e = Engine::new(vec![Panel::new(1, Source::Monitor(0), pose, 1.0, 0.5)]);
        e.raw_laser = true;
        e
    }

    /// Steps `frames` frames of 11 ms from `t`, returning the time after.
    fn run(e: &mut Engine, t: u64, frames: u64, hands: [HandInput; 2], out: &mut Vec<Event>) -> u64 {
        for i in 0..frames {
            e.step(&frame(t + i * 11, hands), out);
        }
        t + frames * 11
    }

    #[test]
    fn a_held_screen_stays_level_when_the_wrist_rolls() {
        let mut e = screen();
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let mut r = hand_at(Vec3::new(0.2, 1.3, -0.2), Vec3::new(0.2, 1.4, -1.0));
        r.grip = true;
        let t = run(&mut e, 0, 2, [rest, r], &mut out);
        assert_eq!(e.grabbed(), Some(1));
        // Roll the wrist 60 degrees about the laser: the screen does not tip.
        r.pose.rot = r.pose.rot * Quat::from_axis_angle(Vec3::FORWARD, 1.0);
        run(&mut e, t, 60, [rest, r], &mut out);
        let p = e.panels[0];
        assert!(p.pose.rot.rotate(Vec3::X).y.abs() < 1e-3, "rolled: {:?}", p.pose.rot.rotate(Vec3::X));
        let to_eye = (EYE - p.pose.pos).normalized();
        assert!(p.pose.rot.rotate(Vec3::Z).dot(to_eye) > 0.999, "faces the eyes");
        // The grabbed spot is still under the laser.
        let ray = r.pose;
        let (_, uv) = p.hit(p.pose, ray).expect("laser on the screen");
        assert!((uv[0] - 0.7).abs() < 0.02 && (uv[1] - 0.5).abs() < 0.02, "spot moved to {uv:?}");
    }

    #[test]
    fn the_laser_passes_through_the_notification_banner() {
        let mut e = screen();
        // A banner right in front of the screen, across the laser's path.
        let banner = Pose::new(Vec3::new(0.0, 1.4, -0.6), Quat::IDENTITY);
        e.panels.push(Panel::new(BANNER_ID, Source::Banner, banner, 1.0, 0.3));
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let mut r = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.4, -1.0));
        r.trigger = true;
        run(&mut e, 0, 3, [rest, r], &mut out);
        r.trigger = false;
        run(&mut e, 33, 3, [rest, r], &mut out);
        assert!(
            !out.iter()
                .any(|ev| matches!(ev, Event::Hover { panel: BANNER_ID, .. } | Event::Mouse { panel: BANNER_ID, .. }))
        );
        assert!(
            out.iter().any(|ev| matches!(ev, Event::Mouse { panel: 1, down: true, .. })),
            "the click reaches the screen"
        );
    }

    #[test]
    fn a_free_angle_screen_turns_with_the_laser() {
        let mut e = screen();
        e.panels[0].free_turn = true;
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let mut r = hand_at(Vec3::new(0.2, 1.3, -0.2), Vec3::new(0.2, 1.4, -1.0));
        r.grip = true;
        let t = run(&mut e, 0, 2, [rest, r], &mut out);
        let before = e.panels[0].pose.rot;
        // Roll the wrist 60 degrees about the laser: the screen rolls with it, as grabbed.
        let roll = Quat::from_axis_angle(r.pose.rot.rotate(Vec3::FORWARD), 1.0);
        r.pose.rot = roll * r.pose.rot;
        run(&mut e, t, 10, [rest, r], &mut out);
        let p = e.panels[0];
        let want = roll * before;
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert!(p.pose.rot.rotate(axis).dot(want.rotate(axis)) > 0.999, "turned with the laser");
        }
        let (_, uv) = p.hit(p.pose, r.pose).expect("laser on the screen");
        assert!((uv[0] - 0.7).abs() < 0.02 && (uv[1] - 0.5).abs() < 0.02, "spot moved to {uv:?}");
    }

    #[test]
    fn grip_and_stick_sideways_resize_smoothly() {
        let mut e = screen();
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let mut r = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.4, -1.0));
        r.grip = true;
        let t = run(&mut e, 0, 1, [rest, r], &mut out);
        r.stick = [1.0, 0.0];
        let mut last = e.panels[0].width_m;
        let mut t = t;
        for _ in 0..45 {
            t = run(&mut e, t, 1, [rest, r], &mut out);
            let w = e.panels[0].width_m;
            assert!(w > last && w - last < 0.02, "each frame grows a little: {last} -> {w}");
            last = w;
        }
        assert!((last - (0.8f32 * 0.495).exp()).abs() < 0.05, "about 0.8 per second: {last}");
    }

    #[test]
    fn let_go_by_the_other_hand_and_it_stays_there() {
        let mut e = screen();
        let mut out = Vec::new();
        let left = hand_at(Vec3::new(-0.25, 1.1, -0.35), Vec3::new(-0.25, 1.1, -1.0));
        let mut r = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.4, -1.0));
        r.grip = true;
        let mut t = run(&mut e, 0, 1, [left, r], &mut out);
        // Aim at the left hand and pull it in until it is there (0.8 m out to 0.4 m: 0.27 s of full stick).
        r.pose = Pose::aim(Vec3::new(0.0, 1.3, -0.1), left.pose.pos);
        r.stick = [0.0, -1.0];
        t = run(&mut e, t, 24, [left, r], &mut out);
        out.clear();
        r.stick = [0.0; 2];
        r.grip = false;
        run(&mut e, t, 1, [left, r], &mut out);
        let p = e.panels[0];
        assert_eq!(p.anchor, Anchor::Hand(Hand::Left), "on the left hand");
        assert!(out.contains(&Event::Haptic { hand: Hand::Left }), "the hand feels it land");
        // Taken away with the right hand and let go in the room: back in the room.
        let mut e2 = e;
        let mut r =
            hand_at(Vec3::new(0.3, 1.3, -0.1), p.world_pose(&[left.pose, r.pose, Pose::new(EYE, Quat::IDENTITY)]).pos);
        r.grip = true;
        let t = run(&mut e2, 0, 1, [left, r], &mut out);
        r.stick = [0.0, 1.0];
        let t = run(&mut e2, t, 40, [left, r], &mut out);
        r.grip = false;
        run(&mut e2, t, 1, [left, r], &mut out);
        assert_eq!(e2.panels[0].anchor, Anchor::World, "let go away from the hand");
    }

    #[test]
    fn drag_to_scroll_pulls_the_page_instead_of_dragging() {
        for on in [false, true] {
            let mut e = screen();
            e.drag_scroll = on;
            let mut out = Vec::new();
            let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
            let mut r = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.45, -1.0));
            r.trigger = true;
            let mut t = run(&mut e, 0, 1, [rest, r], &mut out);
            // Pull down a fifth of the screen's height over a few frames, then let go.
            for i in 1..=5 {
                r.pose = Pose::aim(r.pose.pos, Vec3::new(0.0, 1.45 - 0.02 * i as f32, -1.0));
                t = run(&mut e, t, 1, [rest, r], &mut out);
            }
            r.trigger = false;
            run(&mut e, t, 1, [rest, r], &mut out);
            let notches: i32 =
                out.iter().map(|e| if let Event::Scroll { notches, .. } = e { *notches } else { 0 }).sum();
            let left = out.iter().filter(|e| matches!(e, Event::Mouse { button: MouseButton::Left, .. })).count();
            if on {
                assert!(notches >= 5 && left == 0, "scrolls up, no click: {notches} notches, {left} left");
            } else {
                assert!(notches == 0 && left == 2, "drags: {notches} notches, {left} left");
            }
        }
    }

    #[test]
    fn a_raised_watch_is_pointed_at_where_it_shows_and_keeps_its_place_when_moved() {
        let mut e = Engine::new(vec![Panel::on_wrist(1, Hand::Left, 1.5)]);
        let anchors = [
            Pose::new(Vec3::new(-0.2, 1.2, -0.3), Quat::from_axis_angle(Vec3::X, 0.4)),
            Pose::IDENTITY,
            Pose::IDENTITY,
        ];
        let place = e.panels[0].world_pose(&anchors);
        e.panels[0].lift = 0.08;
        let shown = e.panels[0].world_pose(&anchors);
        assert!((shown.pos - place.pos - place.rot.rotate(Vec3::Y) * 0.08).length() < 1e-5);
        let ray = Pose::aim(shown.pos + shown.rot.rotate(Vec3::Z) * 0.3, shown.pos);
        let (_, uv) = e.panels[0].hit(shown, ray).expect("on it");
        assert!((uv[0] - 0.5).abs() < 1e-3 && (uv[1] - 0.5).abs() < 1e-3, "{uv:?}");
        // Put somewhere while raised: back down, it is that much lower.
        let to = Pose::new(shown.pos + Vec3::new(0.05, 0.0, 0.0), shown.rot);
        e.panels[0].set_world_pose(to, &anchors);
        assert!((e.panels[0].world_pose(&anchors).pos - to.pos).length() < 1e-5);
        e.panels[0].lift = 0.0;
        assert!((e.panels[0].world_pose(&anchors).pos - place.pos - Vec3::new(0.05, 0.0, 0.0)).length() < 1e-5);
    }

    #[test]
    fn the_other_hand_moves_the_watch_along_its_wrist() {
        let left = hand_at(Vec3::new(-0.2, 1.2, -0.3), Vec3::new(0.6, 1.2, -0.3));
        let mut e = Engine::new(vec![Panel::on_wrist(1, Hand::Left, 0.5)]);
        e.raw_laser = true;
        let poses = [left.pose, Pose::IDENTITY, Pose::new(EYE, Quat::IDENTITY)];
        let watch = e.panels[0].world_pose(&poses);
        let turn = e.panels[0].pose.rot;
        let mut out = Vec::new();
        let mut r = hand_at(Vec3::new(0.0, 1.5, -0.1), watch.pos);
        r.grip = true;
        let t = run(&mut e, 0, 1, [left, r], &mut out);
        assert_eq!(e.grabbed(), Some(1), "the other hand grips the watch");
        // Slide it 5 cm and let go.
        r.pose.pos = r.pose.pos + Vec3::new(0.05, 0.0, 0.0);
        let t = run(&mut e, t, 20, [left, r], &mut out);
        r.grip = false;
        run(&mut e, t, 1, [left, r], &mut out);
        let p = e.panels[0];
        assert_eq!(p.anchor, Anchor::Hand(Hand::Left), "still on its wrist");
        assert!((p.world_pose(&poses).pos - watch.pos).length() > 0.03, "moved");
        let same_turn = p.pose.rot.rotate(Vec3::Z).dot(turn.rotate(Vec3::Z)) > 0.9999
            && p.pose.rot.rotate(Vec3::X).dot(turn.rotate(Vec3::X)) > 0.9999;
        assert!(same_turn, "a slide keeps its turn on the wrist");
        // Grip it again and turn the holding hand: the watch tilts with it, and stays tilted once let go.
        r.grip = true;
        let t = run(&mut e, 400, 1, [left, r], &mut out);
        let before = e.panels[0].world_pose(&poses).rot;
        let tilt = Quat::from_axis_angle(r.pose.rot.rotate(Vec3::FORWARD), 0.4);
        r.pose.rot = tilt * r.pose.rot;
        let t = run(&mut e, t, 10, [left, r], &mut out);
        r.grip = false;
        run(&mut e, t, 1, [left, r], &mut out);
        let after = e.panels[0].world_pose(&poses).rot;
        let want = tilt * before;
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert!(after.rotate(axis).dot(want.rotate(axis)) > 0.999, "tilted with the hand");
        }
    }

    #[test]
    fn a_long_hold_still_drags_when_moved_and_right_clicks_when_let_go() {
        let mouse = |out: &[Event]| -> Vec<(MouseButton, bool)> {
            out.iter()
                .filter_map(|e| match *e {
                    Event::Mouse { button, down, .. } => Some((button, down)),
                    _ => None,
                })
                .collect()
        };
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let at = |x: f32| hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(x, 1.4, -1.0));
        for moved in [true, false] {
            let mut e = screen();
            let mut out = Vec::new();
            let mut r = at(0.0);
            let t = run(&mut e, 0, 1, [rest, r], &mut out);
            r.trigger = true;
            // Held still well past the long press.
            let t = run(&mut e, t, (LONG_PRESS_MS + 200) / 11, [rest, r], &mut out);
            assert!(mouse(&out).is_empty(), "nothing yet: {out:?}");
            if moved {
                r = HandInput { trigger: true, ..at(0.2) };
            }
            let t = run(&mut e, t, 5, [rest, r], &mut out);
            r.trigger = false;
            run(&mut e, t, 1, [rest, r], &mut out);
            let want = if moved {
                vec![(MouseButton::Left, true), (MouseButton::Left, false)]
            } else {
                vec![(MouseButton::Right, true), (MouseButton::Right, false)]
            };
            assert_eq!(mouse(&out), want, "moved: {moved}");
        }
    }

    #[test]
    fn a_or_x_right_clicks_where_the_laser_points() {
        let mut e = screen();
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, -1.0));
        let mut r = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.4, -1.0));
        let t = run(&mut e, 0, 1, [rest, r], &mut out);
        out.clear();
        r.right_click = true;
        let t = run(&mut e, t, 3, [rest, r], &mut out);
        let downs: Vec<_> =
            out.iter().filter(|e| matches!(e, Event::Mouse { button: MouseButton::Right, down: true, .. })).collect();
        assert_eq!(downs.len(), 1, "one press: {out:?}");
        assert!(e.engaged(Hand::Right), "the game never sees it");
        r.right_click = false;
        out.clear();
        run(&mut e, t, 1, [rest, r], &mut out);
        assert!(out.iter().any(|e| matches!(e, Event::Mouse { button: MouseButton::Right, down: false, .. })));
        assert!(!out.iter().any(|e| matches!(e, Event::Mouse { button: MouseButton::Left, .. })), "never a left click");
    }

    #[test]
    fn only_controls_that_do_something_are_taken_from_the_game() {
        let pose = Pose::new(Vec3::new(0.0, 1.4, -1.0), Quat::IDENTITY);
        let kb = Pose::new(Vec3::new(1.5, 1.0, -1.0), Quat::IDENTITY);
        let mut e = Engine::new(vec![
            Panel::new(1, Source::Monitor(0), pose, 1.0, 0.5),
            Panel::new(2, Source::Keyboard, kb, 0.6, 0.3),
        ]);
        e.raw_laser = true;
        let mut out = Vec::new();
        let rest = hand_at(Vec3::new(-0.3, 1.2, -0.2), Vec3::new(-0.3, 1.2, 0.5));
        let on_screen = hand_at(Vec3::new(0.0, 1.4, -0.2), Vec3::new(0.0, 1.4, -1.0));
        let on_keys = hand_at(Vec3::new(1.5, 1.0, -0.2), Vec3::new(1.5, 1.0, -1.0));
        run(&mut e, 0, 1, [rest, on_screen], &mut out);
        assert_eq!(
            e.wants(Hand::Right),
            Claims { point: true, click: false, stick: true, right: true },
            "a screen scrolls and right-clicks"
        );
        assert_eq!(e.wants(Hand::Left), Claims::default(), "pointing at nothing takes nothing");
        run(&mut e, 20, 1, [rest, on_keys], &mut out);
        assert_eq!(
            e.wants(Hand::Right),
            Claims { point: true, click: true, ..Claims::default() },
            "keys: no stick, no A/X"
        );
    }

    /// Steps as the run loop does: the engine sees what the claims let through, and settles them for the next frame.
    fn play(e: &mut Engine, claims: &mut [Claims; 2], t: &mut u64, hands: [HandInput; 2]) -> Vec<Event> {
        let (input, mut out) = (frame(*t, hands), Vec::new());
        *t += 11;
        e.step(&input.claimed(*claims), &mut out);
        *claims = Hand::BOTH.map(|h| claims[h.index()].settle(e.wants(h), &hands[h.index()]));
        out
    }

    /// Pulls that hand's trigger for `ms` and lets go: whether a left click came of it.
    fn pull(e: &mut Engine, claims: &mut [Claims; 2], t: &mut u64, mut hands: [HandInput; 2], ms: u64) -> bool {
        let mut out = Vec::new();
        hands[1].trigger = true;
        for _ in 0..ms / 11 {
            out.extend(play(e, claims, t, hands));
        }
        hands[1].trigger = false;
        for _ in 0..2 {
            out.extend(play(e, claims, t, hands));
        }
        out.iter().any(|e| matches!(e, Event::Mouse { down: true, button: MouseButton::Left, .. }))
    }

    #[test]
    fn a_held_grip_does_not_stop_clicks_on_the_watch_but_keeps_them_off_the_desktop() {
        let left = hand_at(Vec3::new(-0.2, 1.2, -0.3), Vec3::new(0.6, 1.2, -0.3));
        let watch = Panel::on_wrist(1, Hand::Left, 0.5);
        let at = watch.world_pose(&[left.pose, Pose::IDENTITY, Pose::IDENTITY]).pos;
        let far = Pose::new(Vec3::new(2.0, 1.4, -1.0), Quat::IDENTITY);
        let mut e = Engine::new(vec![watch, Panel::new(2, Source::Monitor(0), far, 1.0, 0.5)]);
        e.raw_laser = true;
        let (mut claims, mut t) = ([Claims::default(); 2], 0);
        // A fist in the game, and the laser comes onto the watch with it.
        let mut r = hand_at(Vec3::new(0.0, 1.5, -0.1), at);
        r.grip = true;
        for _ in 0..3 {
            play(&mut e, &mut claims, &mut t, [left, r]);
        }
        assert!(!claims[1].point, "the game keeps the grip it has");
        assert_eq!(e.grabbed(), None, "and it does not grab the watch");
        assert!(pull(&mut e, &mut claims, &mut t, [left, r], 100), "the trigger clicks");
        assert!(pull(&mut e, &mut claims, &mut t, [left, r], 1500), "a slow press too");
        // The same fist over a screen: a trigger pull there is the game's.
        let mut s = hand_at(Vec3::new(2.0, 1.4, 0.0), far.pos);
        s.grip = true;
        for _ in 0..3 {
            play(&mut e, &mut claims, &mut t, [left, s]);
        }
        assert!(!pull(&mut e, &mut claims, &mut t, [left, s], 100));
        // A trigger already held when the laser comes onto the watch is not a click either.
        s.trigger = true;
        play(&mut e, &mut claims, &mut t, [left, s]);
        assert!(!pull(&mut e, &mut claims, &mut t, [left, r], 100));
    }

    #[test]
    fn a_locked_watch_stays_put_and_still_clicks() {
        let left = hand_at(Vec3::new(-0.2, 1.2, -0.3), Vec3::new(0.6, 1.2, -0.3));
        let watch = Panel { locked: true, ..Panel::on_wrist(1, Hand::Left, 0.5) };
        let at = watch.world_pose(&[left.pose, Pose::IDENTITY, Pose::IDENTITY]).pos;
        let mut e = Engine::new(vec![watch]);
        e.raw_laser = true;
        let (mut claims, mut t) = ([Claims::default(); 2], 0);
        let mut r = hand_at(Vec3::new(0.0, 1.5, -0.1), at);
        for _ in 0..3 {
            play(&mut e, &mut claims, &mut t, [left, r]);
        }
        r.grip = true;
        play(&mut e, &mut claims, &mut t, [left, r]);
        r.pose.pos = r.pose.pos + Vec3::new(0.02, 0.0, 0.0);
        play(&mut e, &mut claims, &mut t, [left, r]);
        assert!(e.grabbed().is_none() && e.panels[0] == watch);
        assert!(pull(&mut e, &mut claims, &mut t, [left, r], 100), "with the grip squeezed too");
    }

    #[test]
    fn a_screen_too_close_to_be_seen_does_not_catch_the_laser() {
        let left = hand_at(Vec3::new(-0.2, 1.2, -0.4), Vec3::new(0.6, 1.2, -0.4));
        let watch = Panel::on_wrist(1, Hand::Left, 0.5);
        let poses = [left.pose, Pose::IDENTITY, Pose::new(EYE, Quat::IDENTITY)];
        let at = watch.world_pose(&poses).pos;
        let r = hand_at(at + Vec3::new(0.0, 0.0, 0.5), at);
        let mut e = Engine::new(vec![watch, Panel::new(2, Source::Monitor(0), Pose::IDENTITY, 3.0, 1.0)]);
        e.raw_laser = true;
        let mut on = |z: f32| {
            e.panels[1].pose.pos = Vec3::new(0.0, 1.4, z);
            let mut out = Vec::new();
            run(&mut e, 0, 1, [left, r], &mut out);
            out.iter()
                .find_map(|e| if let Event::Hover { hand: Hand::Right, panel, .. } = e { Some(*panel) } else { None })
        };
        assert_eq!(on(EYE.z - 0.02), Some(1), "right at the eyes: gone, so the laser goes on to the watch");
        assert_eq!(on(-0.25), Some(2), "in sight: it is what you point at");
    }

    #[test]
    fn controls_change_hands_only_while_let_go() {
        let all = Claims { point: true, click: true, stick: true, right: true };
        let leaning = HandInput { stick: [0.9, 0.0], trigger: true, right_click: true, ..HandInput::default() };
        // Turning in the game while the laser lands on a screen: the game keeps the stick until it is let go.
        assert_eq!(Claims::default().settle(all, &leaning), Claims::default());
        assert_eq!(Claims::default().settle(all, &HandInput { stick: [0.1, 0.0], ..HandInput::default() }), all);
        // Scrolling while the laser leaves the screen: the overlay keeps the stick until it is let go.
        assert_eq!(all.settle(Claims::default(), &leaning), all);
        assert_eq!(all.settle(Claims::default(), &HandInput::default()), Claims::default());
        // What the overlay has not taken, it does not see.
        let input = FrameInput { hands: [leaning; 2], ..FrameInput::default() };
        let seen = input.claimed([Claims::default(), all]);
        assert_eq!(seen.hands[0].stick, [0.0; 2]);
        assert!(!seen.hands[0].trigger && !seen.hands[0].right_click);
        assert_eq!(seen.hands[1].stick, [0.9, 0.0]);
    }
}
