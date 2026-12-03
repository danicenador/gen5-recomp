//! What the game is doing, told by the overlays in RAM, and when the
//! bottom screen follows it up or down in single-screen mode. The overlay
//! numbers are Black 2 and White 2's.

use crate::nds::machine::BottomScreen;
use std::time::{Duration, Instant};

/// The overworld's overlay: in RAM whenever the player walks around (but
/// not for the moment a map transition takes).
const FIELD_OVERLAY: u16 = 36;

/// Overlays in RAM throughout a battle, from the moment the screen goes black
/// after the trainer's challenge until it goes black again at the end.
const BATTLE_OVERLAYS: &[u16] = &[167, 168, 169, 170];

/// Overlays of menus played on the bottom screen: the bag (142), the party
/// (165), a Pokémon's summary (207, over the party) and the starter choice
/// (316). The naming keyboard's 280 is left out: it stays in RAM through the
/// whole opening, whose speeches are on the top screen.
const MENU_OVERLAYS: &[u16] = &[140, 142, 165, 207, 316];

/// The evolution scene's overlay (`evolution_demo`). After a battle the last
/// battle overlay is still in RAM while it plays.
const EVOLUTION_OVERLAY: u16 = 284;

/// The naming keyboard's overlay. It stays in RAM through the whole
/// opening, Professor Juniper's speeches included, so the keyboard itself
/// is told by the screens: while it is up, the game swaps them, putting
/// engine A on the bottom screen.
const NAMING_OVERLAY: u16 = 280;

/// What the game is doing, going by the overlays in RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scene {
    /// Walking around, or talking, on the overworld. The X menu opens over
    /// it without overlays of its own, and so do some screens opened from
    /// it (the Pokédex, the options, the save prompt), so whether it is
    /// open is read from the game's events instead (`nds::field_menu`).
    Field,
    /// A battle. The bottom screen shows a Poké Ball while the battle plays
    /// out and the command buttons (FIGHT, BAG, RUN, POKéMON, then the
    /// moves) while it waits for the player's choice, as well as the
    /// prompts for forgetting a move to learn a new one.
    Battle,
    /// A Pokémon evolving, on the top screen. The bottom screen stays blank
    /// unless the Pokémon wants to learn a move: then it asks whether to
    /// forget one and lists the moves there.
    Evolution,
    Menu,
    /// The opening, with the naming keyboard on the bottom screen when the
    /// player names themselves and the rival.
    Opening,
    /// The title screen, a map transition: no telling.
    Unknown,
}

pub(super) fn scene(overlays: &[u16]) -> Scene {
    let any = |ids: &[u16]| overlays.iter().any(|id| ids.contains(id));
    // Battles keep their overlays loaded while a party/summary menu takes
    // over, including the move-forgetting screen after a level-up.
    if any(MENU_OVERLAYS) {
        Scene::Menu
    } else if overlays.contains(&EVOLUTION_OVERLAY) {
        Scene::Evolution
    } else if any(BATTLE_OVERLAYS) {
        Scene::Battle
    } else if overlays.contains(&FIELD_OVERLAY) {
        Scene::Field
    } else if overlays.contains(&NAMING_OVERLAY) {
        Scene::Opening
    } else {
        Scene::Unknown
    }
}

/// Whether the bottom screen should be up in `scene`: in menus; in battles
/// and evolutions while they wait for the player, which they show with BG1
/// on; on the field while the X menu, or a screen opened from it, is up;
/// and in the opening while the naming keyboard is.
///
/// A battle's bottom screen shows its Poké Ball on BG2 and BG3 while it
/// plays out, and turns BG1 on for the command buttons, the yes/no question
/// about forgetting a move and the list of moves to forget, which also keep
/// BG3 on. The command buttons fade in on BG0 alone first. An evolution
/// shows only BG0 until its yes/no question adds BG1 and BG2, and forgets
/// moves on the battle's list. `inherited` says the bottom screen is still
/// the one the previous scene left (see `Inherited`): a battle or an
/// evolution says nothing until it has drawn its own.
pub(super) fn scene_wants_panel(
    scene: Scene,
    x_menu: bool,
    bottom: BottomScreen,
    inherited: bool,
) -> Option<bool> {
    match scene {
        Scene::Menu => Some(true),
        Scene::Battle | Scene::Evolution if inherited => None,
        Scene::Battle | Scene::Evolution => Some(bottom.shows_bg(1)),
        Scene::Field => Some(x_menu),
        Scene::Opening => Some(bottom.engine_a),
        Scene::Unknown => None,
    }
}

/// How long a scene must hold before the bottom screen follows it.
const SCENE_SETTLE: Duration = Duration::from_millis(100);

/// Raises and lowers the bottom screen when the scene changes. It acts only
/// on changes, so L2 can still move the screen in any scene until the next
/// change; scenes it cannot tell apart leave the screen alone.
#[derive(Clone, Copy, Debug)]
pub(super) struct SceneWatch {
    /// What it last told the bottom screen to do.
    decided: Option<bool>,
    /// What the scene wants now, and since when.
    wanted: Option<bool>,
    since: Instant,
}

impl SceneWatch {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            decided: None,
            wanted: None,
            since: now,
        }
    }

    /// Given what the scene wants at `now`, whether the bottom screen should
    /// now go up (`Some(true)`) or down (`Some(false)`).
    pub(super) fn update(&mut self, now: Instant, wanted: Option<bool>) -> Option<bool> {
        if wanted != self.wanted {
            self.wanted = wanted;
            self.since = now;
            return None;
        }
        let wanted = wanted?;
        if self.decided == Some(wanted) || now.duration_since(self.since) < SCENE_SETTLE {
            return None;
        }
        self.decided = Some(wanted);
        Some(wanted)
    }
}

/// The bottom screen a scene started with, for as long as it stays the same.
/// A battle starts while the bottom screen still shows the field's C-Gear,
/// whose layers are those of the battle's list of moves to forget, so what
/// a battle or an evolution shows is only told apart once it has drawn its
/// own bottom screen.
#[derive(Clone, Copy, Debug)]
pub(super) struct Inherited {
    scene: Scene,
    /// The bottom screen as the scene began, until it changes.
    bottom: Option<BottomScreen>,
}

impl Inherited {
    pub(super) fn new() -> Self {
        Self {
            scene: Scene::Unknown,
            bottom: None,
        }
    }

    /// Whether `bottom` is still what the previous scene left behind.
    pub(super) fn update(&mut self, scene: Scene, bottom: BottomScreen) -> bool {
        if scene != self.scene {
            self.scene = scene;
            self.bottom = Some(bottom);
        } else if self.bottom != Some(bottom) {
            self.bottom = None;
        }
        self.bottom.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenes_raise_and_lower_the_bottom_screen_once_settled() {
        let start = Instant::now();
        let mut watch = SceneWatch::new(start);
        let field = Some(false);
        // Nothing until a scene has held for a moment.
        assert_eq!(watch.update(start, field), None);
        assert_eq!(watch.update(start + SCENE_SETTLE / 2, field), None);
        assert_eq!(watch.update(start + SCENE_SETTLE, field), Some(false));
        // Then only on a change.
        assert_eq!(watch.update(start + 2 * SCENE_SETTLE, field), None);
        // A map transition (no telling) is too short to count, and coming
        // back to the field changes nothing.
        let t = start + 3 * SCENE_SETTLE;
        assert_eq!(watch.update(t, None), None);
        assert_eq!(watch.update(t + SCENE_SETTLE * 3, None), None);
        assert_eq!(watch.update(t + SCENE_SETTLE * 4, field), None);
        assert_eq!(watch.update(t + SCENE_SETTLE * 6, field), None);
        // A battle raises it, and the field after it lowers it.
        let t = t + SCENE_SETTLE * 10;
        assert_eq!(watch.update(t, Some(true)), None);
        assert_eq!(watch.update(t + SCENE_SETTLE, Some(true)), Some(true));
        assert_eq!(watch.update(t + SCENE_SETTLE * 2, field), None);
        assert_eq!(watch.update(t + SCENE_SETTLE * 3, field), Some(false));
    }

    #[test]
    fn overlays_tell_the_field_from_scenes_on_the_bottom_screen() {
        // Sets seen replaying White 2 to the first battle.
        let field = [12, 27, 33, 35, 36, 66, 74, 80, 112, 279, 281];
        assert_eq!(scene(&field), Scene::Field);
        // The trainer's challenge still runs on the field.
        let challenge = [12, 27, 33, 35, 36, 66, 74, 80, 112, 146, 147, 279];
        assert_eq!(scene(&challenge), Scene::Field);
        let battle = [12, 27, 33, 146, 147, 167, 168, 169, 170, 338];
        assert_eq!(scene(&battle), Scene::Battle);
        let party = [12, 27, 33, 35, 66, 74, 80, 112, 165, 279, 281];
        assert_eq!(scene(&party), Scene::Menu);
        let summary = [12, 27, 33, 35, 66, 74, 80, 112, 165, 207, 279, 281];
        assert_eq!(scene(&summary), Scene::Menu);
        let bag = [12, 27, 33, 35, 66, 74, 80, 112, 142, 279, 281];
        assert_eq!(scene(&bag), Scene::Menu);
        let starter = [12, 27, 33, 35, 66, 74, 80, 112, 279, 281, 316];
        assert_eq!(scene(&starter), Scene::Menu);
        // The opening, with the naming keyboard's 280; a map transition.
        assert_eq!(
            scene(&[12, 27, 29, 139, 162, 280, 281, 294, 331]),
            Scene::Opening
        );
        assert_eq!(
            scene(&[12, 27, 33, 35, 66, 74, 80, 112, 279, 281]),
            Scene::Unknown
        );
        assert_eq!(scene(&[12, 27, 29, 331]), Scene::Unknown);

        let shown = BottomScreen::default();
        assert_eq!(
            scene_wants_panel(Scene::Field, false, shown, false),
            Some(false)
        );
        assert_eq!(
            scene_wants_panel(Scene::Field, true, shown, false),
            Some(true)
        );
        assert_eq!(
            scene_wants_panel(Scene::Menu, false, shown, false),
            Some(true)
        );
        assert_eq!(scene_wants_panel(Scene::Unknown, true, shown, false), None);
    }

    #[test]
    fn battles_raise_the_bottom_screen_for_commands_only() {
        // White 2's engine B DISPCNT through the first battle: 0x1C13 while
        // it plays out, 0x1D13 for the frames the command buttons fade in,
        // 0x1713 while they wait for a choice.
        let layers = |dispcnt: u32| BottomScreen {
            engine_a: false,
            layers: (dispcnt >> 8) as u8 & 0x1F,
        };
        let battle = |dispcnt| scene_wants_panel(Scene::Battle, false, layers(dispcnt), false);
        assert_eq!(battle(0x1C13), Some(false));
        assert_eq!(battle(0x1D13), Some(false));
        assert_eq!(battle(0x1713), Some(true));
        // As it starts, before the Poké Ball shows, no backgrounds are on.
        assert_eq!(battle(0x0013), Some(false));
    }

    #[test]
    fn learning_a_move_raises_the_bottom_screen_for_its_questions() {
        // Oshawott reaching level 17 at Virbank Complex: "Should a move be
        // deleted?" with FORGET and KEEP OLD MOVES! (BG1, BG2 and sprites),
        // the Poké Ball between them, then the moves to forget and a move's
        // details, which leave every layer on.
        let layers = |layers| BottomScreen {
            engine_a: false,
            layers,
        };
        let battle = |bits| scene_wants_panel(Scene::Battle, false, layers(bits), false);
        assert_eq!(battle(0x16), Some(true));
        assert_eq!(battle(0x1c), Some(false));
        assert_eq!(battle(0x1f), Some(true));
        assert_eq!(battle(0x0f), Some(true));
        // It evolves next, with battle overlay 170 still in RAM; the bottom
        // screen shows BG0 and sprites, all blank, unless a question is up.
        let evolution = [12, 27, 33, 139, 166, 170, 284, 285, 287, 338];
        assert_eq!(scene(&evolution), Scene::Evolution);
        let evolving = |bits| scene_wants_panel(Scene::Evolution, false, layers(bits), false);
        assert_eq!(evolving(0x11), Some(false));
        assert_eq!(evolving(0x17), Some(true));
        // Forgetting a move from the field opens the summary over it.
        assert_eq!(scene(&[12, 27, 36, 207, 284]), Scene::Menu);
    }

    #[test]
    fn a_battle_waits_for_its_own_bottom_screen() {
        // The battle's overlays load while the bottom screen still shows the
        // field's C-Gear (every layer on), the same layers as the list of
        // moves to forget; the battle draws its Poké Ball 32 frames later.
        let c_gear = BottomScreen {
            engine_a: false,
            layers: 0x1f,
        };
        let poke_ball = BottomScreen {
            engine_a: false,
            layers: 0x14,
        };
        let mut inherited = Inherited::new();
        assert!(inherited.update(Scene::Field, c_gear));
        let battle = Scene::Battle;
        assert!(inherited.update(battle, c_gear));
        assert_eq!(scene_wants_panel(battle, false, c_gear, true), None);
        assert!(!inherited.update(battle, poke_ball));
        assert_eq!(
            scene_wants_panel(battle, false, poke_ball, false),
            Some(false)
        );
        // Once the battle has drawn its own screen, the same layers are its.
        assert!(!inherited.update(battle, c_gear));
        assert_eq!(scene_wants_panel(battle, false, c_gear, false), Some(true));
    }

    #[test]
    fn battle_submenus_keep_the_bottom_screen_up_until_the_menu_closes() {
        let background = BottomScreen {
            engine_a: false,
            layers: 0x1c,
        };
        let mut overlays = BATTLE_OVERLAYS.to_vec();
        for menu in MENU_OVERLAYS {
            overlays.push(*menu);
            assert_eq!(scene(&overlays), Scene::Menu);
            assert_eq!(
                scene_wants_panel(scene(&overlays), false, background, false),
                Some(true)
            );
            overlays.pop();
        }
        assert_eq!(scene(&overlays), Scene::Battle);
        assert_eq!(
            scene_wants_panel(scene(&overlays), false, background, false),
            Some(false)
        );
    }

    #[test]
    fn the_opening_raises_the_bottom_screen_for_the_naming_keyboard() {
        // The game shows the keyboard with the screens swapped (POWCNT1
        // bit 15 clear), and Juniper's speeches with engine B below.
        let juniper = BottomScreen {
            engine_a: false,
            layers: 0x15,
        };
        let keyboard = BottomScreen {
            engine_a: true,
            layers: 0x1F,
        };
        assert_eq!(
            scene_wants_panel(Scene::Opening, false, juniper, false),
            Some(false)
        );
        assert_eq!(
            scene_wants_panel(Scene::Opening, false, keyboard, false),
            Some(true)
        );
    }

    #[test]
    fn the_x_menu_holds_the_bottom_screen_up_until_it_closes() {
        // The overlays and the game's field menu, step by step, as White 2
        // showed them touring the X menu in the Pokémon Center and saving.
        let field = [12, 27, 33, 35, 36, 65, 74, 80];
        let pokedex = [12, 27, 33, 35, 36, 65, 74, 80, 301, 302];
        let trainer_card = [12, 27, 33, 35, 65, 74, 80, 186];
        let options = [12, 27, 33, 35, 36, 65, 74, 80, 139, 140];
        let save = [12, 27, 33, 35, 36, 65, 74, 87];
        let steps: [(&[u16], bool, Option<bool>); 12] = [
            (&field, false, Some(false)),
            // X opens the menu, which has no overlays of its own.
            (&field, true, Some(true)),
            // B in the Pokédex, the trainer card or the options goes back
            // to the menu, which stays open.
            (&pokedex, true, None),
            (&field, true, None),
            (&trainer_card, true, None),
            (&field, true, None),
            (&options, true, None),
            (&field, true, None),
            // Saving closes the menu by itself.
            (&save, true, None),
            (&field, false, Some(false)),
            // B in the menu closes it too.
            (&save, true, Some(true)),
            (&field, false, Some(false)),
        ];
        let start = Instant::now();
        let mut watch = SceneWatch::new(start);
        for (step, &(overlays, menu, expected)) in steps.iter().enumerate() {
            let wanted = scene_wants_panel(scene(overlays), menu, BottomScreen::default(), false);
            let t = start + SCENE_SETTLE * 4 * step as u32;
            assert_eq!(watch.update(t, wanted), None, "step {step}");
            assert_eq!(
                watch.update(t + SCENE_SETTLE * 2, wanted),
                expected,
                "step {step}"
            );
        }
    }
}
