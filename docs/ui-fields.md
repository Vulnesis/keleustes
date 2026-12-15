# Form fields and dialogs

Every form in the desktop app uses the fields in `crates/kls-ui/src/kit/field.rs` and the dialog in `kit/dialog.rs`. Screens do not add egui's own text boxes, dropdowns, checkboxes or windows.

## Which field

| The value is | Use |
|---|---|
| Short text | `text` (`.mono()` for paths, ids and globs) |
| A secret | `secret` |
| A number | `number` with a `Num` (range, step, unit) |
| One of up to about four short choices | `segments` |
| One of five or more, or of names that change | `select` |
| Free text with likely values | `suggest` |
| Inherited, on or off | `tri` |
| A list | `tags`, or `tags_str` when it is stored as one string |
| Several of a short fixed set | `choices` |
| A setting that is on or off | `switch` |
| A confirmation, or a picked row | `check` |
| Long text | `area`, or `area_with` for buttons inside its frame |
| Text, or a file that holds it | `text_or_file` |
| Something nobody can edit here | `read_only` |
| A filter above a list | `Field::search` and `filter` |

## Layout

| To | Use |
|---|---|
| Put fields side by side, stacking when narrow | `field::row` |
| Put chips, buttons and fields on one line | `field::bar`, with `field::in_bar` around a field that has a label |
| Hide less common options | `field::disclosure` ("More options") |
| Lay a wide dialog out in columns that scroll on their own | `Parts::panes` |
| List facts nobody can edit | `field::facts` |
| Ask before deleting, revoking or stopping | `dialog::confirm` |
| Put a full-height button on a page | `dialog::go_button`, `plain_button`, `danger_button` |

`crates/kls-ui/tests/shared_fields.rs` fails when a screen uses egui's own inputs or windows. Its short list of exceptions holds the whole-file editors.

## Rules

- The label sits above the field and the unit inside it. Help is written under the field, not in a tooltip.
- Showing a form changes nothing. A stored value that is not among the choices is kept and shown, a blank number stays blank, and `tags_str` rewrites its string only when the list is edited.
- State is never shown by colour alone: "Changed", "Needs a restart" and range errors are words.
- A disabled field says why under it.
- `.tag("launch")` or `.tag("after start")` says when a setting takes effect, and `.flag()` names the flag or command it becomes. The tag is a word, not only a colour.
- A counter appears only where the code behind the field has a limit, in the unit that code counts (`Limit::Chars` or `Limit::Bytes`).
- A dialog has one main action, named with a verb. Its footer says what will happen, or what is missing while the action is off.
- Esc, Cancel and X close a dialog. A click outside closes it only while nothing in it has been edited. Esc closes an open dropdown first.

## Settings

The Settings screen is built from `config::sections()` in `kls-core/src/audit/config.rs`. A setting's kind picks its control, so a new setting needs no UI code. Keep the unit out of the label and give it as `.unit("minutes")`; `.step()` sets how far - and + move, and `.hint()` gives an example for an empty box.

- Each section is its own page. Edits on several pages are saved together.
- The theme, the chat webhook and the Kanban token are stored at once, not by Save.
- Search looks at labels, keys and help, from the start of a word.

## Checking by eye

- `cargo run -p kls-ui --example fields` shows every field and its states.
- `cargo run -p kls-ui --example screens -- budgets` opens one screen over an empty temporary database. Nothing listens and your own data is not read.

Both take `--light` and `--shot out.png`. `screens` also takes `--do click:x,y`, `--do type:text` and `--do key:Escape` to reach a dialog first.
