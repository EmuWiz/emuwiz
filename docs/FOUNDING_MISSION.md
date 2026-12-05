# EmuWiz founding mission

This is the identity and long-term direction of EmuWiz (formerly ArchiveFS),
set by the owner on 4 December 2026. Every architecture, roadmap and feature
decision is measured against it.

## Where we started

Before EmuWiz, Blue, EasyWiz, the Cheat Finder and everything else, the project
began with Ratarmount and a simple ambition: access, understand and play
enormous game collections without constantly downloading, extracting,
duplicating and managing storage.

Ratarmount and transparent archive access are foundational architecture, not
secondary features.

## Permanent objectives

- One unified playable library across local, compressed and remote storage.
- Read games directly from archives wherever technically possible.
- Mount and access games on demand.
- Avoid full downloads, permanent extraction and unnecessary duplication.
- Support generic seekable storage sources without depending on a particular
  provider.
- Keep acquisition services external and user-controlled.
- Make storage management largely invisible to the gamer.
- Preserve original games, and keep saves, cheats, metadata and indexes
  separately.
- Make selecting and playing a game as straightforward as possible.

All newer functionality complements this architecture: identification,
independent scrapers, RomM, EasyWiz, the Cheat Finder, saves, mods and emulator
management. Dockerisation must preserve and strengthen this foundation, not
bypass it.

## Ease of use

Ease of use is an equally important founding principle, alongside Ratarmount
and storage freedom. EmuWiz absorbs technical complexity rather than passing it
to the user.

The ordinary experience is: add your collection, choose a game and play.

- Handle archive access, emulator selection, configuration, firmware readiness,
  metadata, saves and session cleanup automatically wherever possible.
- Use sensible defaults, plain English, automatic recovery and straightforward
  choices. Keep advanced controls available without cluttering the ordinary
  experience.
- Avoid unnecessary confirmations, repeated questions, confusing technical
  terms, and workflows that require users to understand the underlying
  infrastructure.
- EasyWiz embodies this throughout the application; it is not merely a
  prettier interface.

## The three questions

Measure every feature against these:

1. Does it make games easier to access and play?
2. Does it reduce unnecessary storage or technical work?
3. Does it preserve the user's freedom and control?

## Working rules that follow from it

- Use existing code, upstream Ratarmount improvements and established
  open-source solutions first. Where Ratarmount has a genuine technical
  limitation, investigate alternatives without abandoning its role or
  rebuilding working functionality.
- Source archives and remote collections stay read-only. Bulk speculative reads
  of remote-backed collections are avoided; reuse cached evidence and indexes.
