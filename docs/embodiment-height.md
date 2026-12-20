<!-- © 2026 aiaiaiai · aiaiaiai.org -->
<!-- SPDX-License-Identifier: MPL-2.0 -->

# Embodiment height

Status: v0.1  
Owner: `nilxone-identity`  
Specification: 0x1 Core and Client Architecture, "Character Height"

Every embodiment stands at its own height. Core draws it once, at random within
the range its model allows, keeps it for good, and hands clients a scale.
The height never leaves Core and no client shows a number.

## Ranges

The catalogue is the `avatar_model_heights` table (migration 0050), one row a
model: its kind, its inclusive range and the height its asset is published at.

| Model | Kind | Range | Published at |
| --- | --- | --- | --- |
| `eva-study` | human | 1550–1750 mm | 1700 mm |
| `adam-study` | human | 1700–1850 mm | 1830 mm |
| `kai-study` | human | 1550–1850 mm | 1760 mm |
| `avaia` | avaia | 1200–1400 mm | 1659 mm |
| `avaia-cleaner` | avaia | 1200–1400 mm | 1659 mm |

A new model is a new row. Its published height must match the asset it names.

## When a height is drawn

- An Avaia gets one when it is created. Without a chosen chassis it is the
  bare `avaia`.
- A human Bond gets one when it first chooses a model. Before that it has no
  range, no height and no scale.
- Embodiments that existed before 0050 got one draw each during the migration.

Triggers on `identities` do the drawing, so every write path follows the rule,
including the bot's model picker.

## Changing the model

A change never draws again. The stored height stays when the new range holds
it, and otherwise moves to the nearest end of that range. Switching back and
forth cannot re-roll a height.

## What clients receive

`IdentityRepository::avatar_scale` (human Bond) and
`IdentityRepository::avaia_avatar_scale` (the Avaia an owner owns) return the
stored height divided by the model's published height, or `None`. Clients apply
it uniformly to the whole model. It carries no age and no measurement of the
owner, and it never changes how an interaction completes.
