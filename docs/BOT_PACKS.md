# Bot packs

A bot pack is a session bot character in one JSON file. Add one in Settings → Editor → Session bot → Import a bot…, or describe one under "Make one with AI…" and the AI panel's provider draws it. Then say what to change ("bigger ears", "a blue scarf") as often as you like: each answer is a new version, a change is made to the version shown (pick an earlier one to go back), and "Try again" asks the last change once more. Each bot's ✦ button (Improve with AI) opens the same chat on a bot you have; "Save changes" replaces it. A change sends the bot shown along with what you write; a bot over 45 KB is too big for the AI to send back whole, so change it in the editor. "Build one…" puts a bot together from parts you pick (a body, eyes, a mouth, an extra, colours and an idle animation), with every mood part, and can hand it to the editor to fine-tune. "New bot…" and each bot's Edit button open an editor next to a live preview: its Simple tab changes the colours, the animations (faster, slower, on or off) and the moves without code, and lists the mood parts the drawing has; the other tabs hold the drawing and CSS. Export a bot to share it. [examples/whiskers.databrain-bot.json](examples/whiskers.databrain-bot.json) is a complete pack to start from. This page and the example are also what the AI is given to make one (`crates/ai/src/bot.rs`).

A pack only draws and animates itself. DataBrain checks it when it is added and again every time it is drawn (`ui/src/lib/botPack.ts`). Anything else is taken out, and the import dialog lists what was removed.

## The file

```json
{
  "format": "databrain-bot",
  "version": 1,
  "id": "whiskers",
  "name": "Whiskers",
  "author": "Ann",
  "description": "An orange cat that wags its tail.",
  "svg": "<svg viewBox=\"0 0 100 100\">…</svg>",
  "css": ".tail { animation: wag 1s infinite; } @keyframes wag { … }",
  "moves": { "down": "chute", "floor": "run" },
  "jetTop": 90
}
```

| Field | What |
|---|---|
| `format`, `version` | Always `"databrain-bot"` and `1`. |
| `id` | Lowercase letters, digits and dashes, up to 32 characters, starting with a letter or digit. Any other id is turned into one (`Mr. Cat!` becomes `mr-cat`), a missing one is made from the name, and one another pack has gets a number (`whiskers-2`). Importing a pack whose id you have offers to replace that bot. |
| `name` | Up to 40 characters. `author` (60) and `description` (200) are optional. Longer text is cut. |
| `svg` | One `<svg>` element, drawn in the bot's square. Its `viewBox` is used (`0 0 100 100` when missing). |
| `css` | The animations. See below. |
| `moves.down` | How the bot comes back from high up: `"chute"` (a parachute) or `"jet"` (the jets under it). |
| `moves.floor` | How it crosses the floor near the corner: `"run"`, `"hop"` or `"roll"` (the whole drawing turns as it rolls). Far from the corner every bot flies home on its jets. |
| `jetTop` | Where the jets sit, from the top of the square, in percent (40 to 100; 86 when missing). Put them under the feet. |

A pack is at most 100 KB, and its drawing at most 1,500 elements. At most 20 packs are kept.

## Moods

The bot shows its mood through class names in the drawing. They work the same way as for the built-in characters (`ui/src/components/BotCharacter.tsx`):

| Class | Shown |
|---|---|
| `eyes-open` | Normally. Add `bot-blink` to make it blink. |
| `eyes-happy` | After a good run or a click, and while flying. |
| `eyes-closed` | While asleep. |
| `m-smile` | Normally. |
| `m-o` | While thinking, asleep, carried or falling. |
| `m-worry` | After a failed run. |
| `bot-tint` | A red tint after a failed run. Give it the shape of the body. |
| `bot-look` | Follows the pointer: put the eyes in it. |
| `bot-floaty` | Floats up and down: put the whole character in it. |
| `bot-shadow` | A shadow that shrinks as the bot floats up. |

## Animations

The CSS animates the drawing only. Every rule picks elements inside the pack's own `<svg>`. To animate by mood or move, start the selector with `:scope` and the state:

```css
.tail { transform-origin: 68px 78px; animation: wag 1.2s ease-in-out infinite; }
@keyframes wag { 0%, 100% { rotate: -12deg; } 50% { rotate: 14deg; } }
:scope.is-think .tail { animation-duration: .4s; }
:scope[data-move="run"] .paw { animation: step .25s infinite alternate; }
```

The moods are `is-idle`, `is-think`, `is-alert`, `is-happy`, `is-sleep`, `is-drag` and `is-hop` (just clicked). The moves (`data-move`) of the classic way home are `chute`, `jet`, `ignite`, `fly`, `land`, `fall`, `run`, `hop` and `roll`. The other ways home add `aim`, `reel` and `swing` (grappling hook), `vanish` and `appear` (teleport), `pull` and `fling` (slingshot), `skate`, `dig`, `tunnel` and `emerge`, `fold`, `glide` and `unfold` (paper plane), `balloon` and `burst`, and `slide` and `getup`; after a drag there are `thrown`, `splat`, `dizzy` and `hang`. DataBrain draws what those ways need (the rope, the board, the plane) around any bot, packs included. Telekinesis, the portal, the stretch, the car and the barrel roll belong to the built-in characters and aren't picked for a pack.

The acts (`data-act`) are little scenes: while idle `yawn`, `stretch`, `sneeze`, `fly`, `fish`, `coffee`, `book` and `juggle`, and as reactions `wait` (a long run), `boom` (a failed run), `dance` (it worked), `lift` (a big result), `parcel` (an export finished), `grumpy` (clicked too often) and `shy`. DataBrain draws their props; a pack can move its own drawing along, for example `:scope[data-act="dance"] .tail { animation: wag .3s infinite; }`. The preview next to a pack's editor plays each mood, move, trick and act.

What the CSS can use:

- **Rules:**
  - style rules and `@keyframes` (at the top level, not inside `@media`);
  - `@media` with one query: `(prefers-reduced-motion: reduce | no-preference)` or `(prefers-color-scheme: dark | light)`, holding style rules.

  Nothing else is kept: no `@import`, `@font-face` or `@supports`, and no queries joined with `and`.
- **Selectors:**
  - names, classes, `#ids` and combinators;
  - `:first-child`, `:last-child`, `:only-child`, `:first-of-type`, `:last-of-type`, `:only-of-type`, `:empty`;
  - `:nth-child(…)`, `:nth-last-child(…)`, `:nth-of-type(…)` and `:nth-last-of-type(…)` with a plain formula (`2n+1`, `odd`);
  - `:not(.one-class)`;
  - `[attr]`, or `[attr=value]` with `=`, `~=`, `|=`, `^=`, `$=` or `*=`, without quotes.

  `:is()`, `:where()`, `:has()`, `:root` and `:hover` are not allowed: the drawing takes no pointer events, so `:hover` would never match. Quotes are allowed only in `:scope[data-move="…"]` and `:scope[data-act="…"]`.
- **Properties:**
  - transforms (`transform`, `transform-origin`, `transform-box`, `translate`, `rotate`, `scale`);
  - `opacity`, `visibility`, `display`;
  - `fill`, `fill-opacity`, `fill-rule`, and `stroke` with its `-width`, `-opacity`, `-dasharray`, `-dashoffset`, `-linecap`, `-linejoin` and `-miterlimit`;
  - `paint-order`, `vector-effect`, `color`, `stop-color`, `stop-opacity`, `flood-color`, `flood-opacity`, `filter`, `mix-blend-mode`;
  - SVG geometry (`r`, `cx`, `cy`, `rx`, `ry`, `x`, `y`, `width`, `height`);
  - text (`font-size`, `font-weight`, `font-style`, `letter-spacing`, `text-anchor`, `dominant-baseline`);
  - `animation*` and `transition*`, and custom properties (`--name`).
- **Values:** no quotes, backslashes or image functions. `url()` only as `url(#an-id-in-the-drawing)`.

Keyframe names and ids get the pack's prefix in the page. The app's own keyframes (`bot-float`, `bot-blink`, …) can be used as they are.

The import dialog plays every mood and move of the pack, and lists anything the check took out. What is taken out is gone from the pack DataBrain keeps, and from the file you export. The CSS is kept as the check reads it: one rule per line, without comments.

## What the drawing can't have

The SVG goes through DOMPurify's SVG profile, which removes:

- `<script>`, `<foreignObject>`, `<style>`, `<image>`, `<a>`, `<use>`, and SMIL animation (`<animate>`, `<set>`, …);
- event handlers (`onclick` and the like) and `style` attributes;
- links other than `#an-id-in-the-drawing`;
- `url()` other than `url(#id)`;
- attribute values with quotes, backslashes or image functions;
- ids that name something in the page (`head`, `cookie`, …).

The drawing is painted in a box a quarter bigger than the bot on each side, with `contain: paint` and no pointer events. It can't draw over the app or take its clicks.
