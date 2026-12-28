# Design

**Vesper** is a Rust tool that crawls webnovel sites, downloads chapters, and
packages them into EPUB files. It has two faces sharing one codebase: a CLI for
control and export, and a lightweight background sync that keeps subscribed
novels current.

This document records the decisions made and *why*, so they don't get
re-litigated later. CLAUDE.md holds the short rules-of-the-road and points here
for depth.

## Shape of the system

- **One binary, Cargo workspace.** A `core` library crate (fetch, extract,
  store, EPUB) plus a single binary exposing subcommands. The "service" is not a
  separate program — it is the same binary invoked in a sync mode by the OS
  scheduler. This keeps the CLI and the background worker sharing identical code
  instead of drifting apart, and it is one artifact to distribute.

- **The CLI owns:** subscription management (subscribe/add-source/unsubscribe/
  subs/refresh), fetch, EPUB export, prune, `config`/`profiles` display, and
  service install/uninstall/status. No TUI — plain commands and arguments.

- **The background sync is a dumb poller:** check subscribed novels for new
  chapters, fetch the deltas, store them, and (conditionally) trigger export. It
  never makes policy decisions the CLI hasn't configured.

## Sources (multi-site)

The system is built around a **source adapter** abstraction so new sites are
added without rewriting the core.

- A `Source` trait defines what any site must provide: match a URL to this
  source (by host), discover the chapter list, extract chapter content, extract
  metadata (title / author / cover / status), and declare its fetch tier.
- **Two ways to implement a source:**
  1. A **generic, config-driven adapter** for the common case — server-rendered
     pages, CSS-selectable content, `?page=N`-style ToC pagination. A site that
     fits becomes a declarative site *profile* (host, content selector,
     chapter-link marker, pagination parameter), added as an `.ini` file without
     recompiling.
  2. A **hand-written Rust adapter** implementing the same trait, for sites too
     weird for the generic one (JS-rendered, AJAX ToC, odd auth).
- Reach for a bespoke adapter only when a site earns it. novgo.net is a profile
  for the generic adapter; every other shipped site needed a hand-written one.
- **The data model is a logical novel with one or more ranked sources**, not a
  per-source subscription. A novel (identified by author + title) is fed by a
  primary source plus optional fallbacks, ordered by preference. This revises an
  earlier call (independent per-source subscriptions), which would have collided
  on the author/title output path — two sources of the same novel resolve to the
  same `<author>/<novel>/<novel>.epub`.
- **Subscribing to an already-followed novel from a new site adds an alternate
  source** to the existing novel rather than creating a duplicate. This is
  **user-confirmed** — cross-site titles differ (romanizations, alternate
  names), so duplicate detection is never silent. One logical novel => one EPUB
  at the author/novel path, regardless of source count.
- **Active fallback sync.** Sync pulls from the primary source; for chapters the
  primary is missing, it gap-fills from fallbacks by priority, matched on chapter
  number. The **primary is authoritative for content** — fallbacks only supply
  chapters the primary lacks, never overwrite. Warn when sources' chapter counts
  diverge substantially: cross-source numbering is only approximately aligned
  (sites split, group, and number prologues/bonus chapters differently), so
  gap-fill by number is best-effort, not a guaranteed 1:1 mapping.
- Chapter URLs are source-specific; URL-to-source resolution is by host.

## Background sync: scheduled invocation, not a resident daemon

We run the sync as a **scheduled invocation**, not a long-lived process. The OS
scheduler launches the binary in sync mode every N minutes; it syncs, then
exits. When it is not actively syncing it uses **zero** memory, because nothing
is resident. This directly serves the "as little memory as possible, runs
unnoticed" goal.

A novel poller has no reason to hold state between runs — "last-seen chapter"
lives in the DB, not in RAM — so the main thing a resident daemon would buy
(in-memory state, sub-interval reactivity) is wasted here.

- **Windows (primary target):** Task Scheduler, every N minutes. `install`
  registers a windowless task via a hidden VBS launcher (see the "Windowless
  scheduled task" resolved item); `uninstall` removes it. Shelling out to
  `schtasks.exe` is far less code than implementing a real Windows Service.
- **Portability:** put service install/uninstall behind a small trait so a
  systemd user unit (Linux) or launchd plist (macOS) can slot in later without
  touching the rest. Do Windows first; do not let this one component's
  portability block the core.
- **Future option:** a resident daemon (tokio `current_thread` flavor) can be
  added later for staggered per-host workers with shared live rate-limit state,
  without changing the CLI or DB. Not now.

- **Overlap guard:** scheduled invocation can double-fire if one run runs long.
  Take a process-level lock (lockfile or SQLite lock) at the start of a sync run
  so two runs can't stomp each other.

## Storage

- **SQLite (WAL mode) is the single source of truth.** One file, transactional,
  no thousands-of-tiny-files overhead. WAL lets the CLI and a sync run touch it
  concurrently from separate processes. Chapters are rows, not loose files.

- **Location: `%LOCALAPPDATA%`, not roaming `%APPDATA%`.** In domain/enterprise
  setups roaming `%APPDATA%` is synced to a server on login; we do not want
  gigabytes of novel text roaming. Use the `directories` crate's
  `data_local_dir()`.

- **Store cleaned text / minimal XHTML, not raw HTML.** The raw page is ~50 KB
  of ads and boilerplate around ~15 KB of actual chapter, so extracting at fetch
  time is roughly a 3x space win before anything else. Optional zstd compression
  on the stored text.

- **Schema sketch** (multi-source aware from day one, so fallbacks need no later
  migration):
  - `novels` — the logical book: id, title, author, cover_url, status_hint,
    derived_state (backfilling / live / likely-complete), timestamps.
  - `sources` — id, novel_id, source_name, url, priority (1 = primary),
    last_seen_chapter, last_synced_at. A novel has one or more.
  - `chapters` — novel_id, number, title, body, source_id (provenance which
    source supplied it), fetched_at, exported flag. Keyed by (novel_id, number):
    the primary's content wins; fallbacks only fill missing numbers.

- **Right-sizing the storage fear:** a chapter is ~2,000–4,000 words ≈ 12–25 KB
  plaintext, ~5–8 KB compressed. A 2,500-chapter novel is ~15–25 MB compressed.
  A hundred such novels is a few GB. This is text, not video. The real
  ballooning risk is **images** (illustrated novels) — if image support is ever
  added, that is where a hard cap and aggressive retention earn their keep.

## Fetching and politeness

- **Tiered fetcher behind a trait.** Pick the cheapest tier that works per-site;
  `build_source` selects it by host:
  1. `ReqwestFetcher` — plain `reqwest` with a browser UA + consistent browser
     headers (chikari and novgo need only this).
  2. `CurlFetcher` — shells out to the system `curl` (built into Windows 10+).
     Used for freewebnovel, scribblehub and, since November 2026, royalroad,
     whose Cloudflare challenges reqwest's TLS ClientHello even with browser
     headers/HTTP-1.1 and even though both use Schannel; curl's ClientHello passes. Chosen over pulling in a heavyweight
     TLS-impersonation stack (originally sketched as `rquest`). `get` sends a full
     browser header set plus a `Referer`, and a `post` method (added to the
     `Fetcher` trait, default-erroring elsewhere) sends form-encoded AJAX POSTs —
     both required by scribblehub's header-strict Cloudflare and admin-ajax ToC.
  3. Further escalation, if a site ever needs it: `rquest` fingerprint
     impersonation, or a headless browser / FlareSolverr used once to obtain a
     `cf_clearance` cookie handed to a fast client — never a browser per chapter.
     Not built: when novgo.net challenged every request for a week in September
     2026, the profile was dropped instead (see Decided against).

- **Adaptive rate control, per host.** Start at a modest delay (~1–2s) with a
  single request in flight per host and jitter on the delay. On 429/503 or a
  `Retry-After` header, back off immediately and honor `Retry-After` exactly,
  then settle back down. One worker per host; parallelism only *across* distinct
  hosts, never within one host.

- **Resume on disk.** Every chapter is persisted as it lands, so a throttle or
  crash costs a pause, not a restart. This also makes it cheap to experiment
  with a faster delay.

- **Hard line:** no proxy-rotation / IP-cycling / ban-evasion machinery. That
  exists to keep hammering a site that is trying to make you stop; against small
  operators it is the harmful case, not personal archival. Adaptive
  fast-with-backoff is both the polite and the optimal strategy — they coincide.

## Completion detection (don't trust the label)

Site status labels are unreliable — a novel is sometimes marked "Completed"
while still receiving updates (and occasionally the reverse). So the label is a
**hint, never ground truth.** The authoritative signal is **observed activity.**

- **Observed new chapters always win.** If the poller sees new chapters appear,
  the novel is ongoing whatever the label says. New chapters immediately set the
  state to *Ongoing* and reset the quiet timer.
- **The label only modulates poll cadence.** A "Completed" label plus a long
  quiet period lets us poll *less often* — it never makes us stop.
- **Never stop polling until the user unsubscribes.** A novel believed complete
  is still polled at a reduced cadence, so a surprise revival (bonus chapters,
  the author returns) is caught. This handles mislabeling in both directions.
- **Derived state**, roughly:
  - *Ongoing* — recent new chapters observed, or labeled ongoing.
  - *Likely complete* — labeled complete AND no new chapters for a long grace
    window. Polled at reduced cadence, not abandoned.
- Where a site exposes no status at all, "no new chapters for 30+ days" means
  *dormant*, not *complete* — a hiatus is not completion; never mark a novel
  finished on silence alone.
- The site's status field (freewebnovel's `og:novel:status`, chikari's `status`)
  still feeds this as a hint
  — knowing which value means "completed" is useful, but it is never the sole
  basis for the *Likely complete* state or for purging (see retention).

## Retention (resolves the delete-vs-append collision)

Two desired features fight: "delete raw chapters after export" and "append new
chapters to the existing EPUB later." The clean, robust way to update an EPUB is
to **regenerate it from the DB** (an EPUB is a ZIP with an internal spine/nav;
splicing into it in place is fragile). But if chapters were deleted after
export, regeneration is impossible. Resolution:

- **Ongoing novels keep their chapters in the DB** (the working set). Text is
  cheap, and this keeps appends as simple regenerate-from-DB operations.
- **Retention/deletion applies only to *Likely complete* novels** (see
  Completion detection) — labeled complete AND observably quiet for the grace
  window AND a final export done. It deliberately does **not** fire on the label
  alone, so a mislabeled-but-still-updating novel is never purged: its observed
  activity keeps it *Ongoing*. Once purged, the EPUB is the archive of record.
- **Revival after purge:** if a purged novel later gets new chapters, it reverts
  to *Ongoing* and its working set is re-hydrated (re-fetch the tail from source,
  or read existing chapters back from the EPUB) before appending. Purged numbers
  are recorded, so a recheck that finds nothing new downloads nothing; the
  re-fetch happens only on a real revival or when asked for with `vesper fetch`. The generous
  quiet grace window makes this rare. Until the working set is whole again, no
  export may replace the EPUB: every write checks the chapter numbers already
  in the file and refuses one that would drop any, so an interrupted
  re-download can't overwrite the archive of record with a fragment.

- **Safe retention semantics:** delete a raw chapter only after it has been
  successfully exported AND `retention_days` have passed. `0` = purge on export;
  a positive N = keep exported chapters N days as a safety buffer, then purge. An
  **un-exported chapter is never deleted by retention**, regardless of age.

## EPUB export

- **Per-subscription state machine drives automatic export** (replaces a fuzzy
  "majority of chapters exist" threshold):
  - **Backfilling** — initial bulk download in progress. No auto-export, no
    auto-append (don't rebuild the EPUB on every batch).
  - **Caught up / Live** — backfill finished. On the *transition* into this
    state, do one automatic full export. Thereafter each delta of new chapters
    triggers an auto-append.
  - `auto_export` and `auto_append` are separate config toggles.

- **"Append" = regenerate from DB, not ZIP surgery.** Cheap and always correct.

- **Atomic writes.** Write to a temp file, then rename over the target. A crash
  mid-write never corrupts a good existing EPUB.

- **Locked-file safeguard:** if the rename/replace fails with a sharing
  violation (Calibre has it open, an e-reader is mounted, OneDrive is syncing),
  mark that novel's export `pending` and retry next sync cycle. The failed
  replace *is* the lock signal — no separate lock-tracking needed.

- **Output location:** default `C:\Users\<user>\Documents\lightnovels`,
  configurable.
  - **OneDrive caveat:** on Windows 11 `Documents` is often OneDrive-backed, so
    EPUBs there auto-upload. May be desirable (sync to devices) or not
    (bandwidth). Surface it in the generated config as a choice.
  - **Filename sanitization is mandatory:** strip Windows-illegal
    `<>:"/\|?*`, trailing dots/spaces, and reserved names (`CON`, `PRN`,
    `NUL`, …), or exports fail on real titles.
  - **Folder layout: `<library>/<author>/<novel>/<file>.epub`.** The library
    root defaults to `Documents\lightnovels`. Each author is a folder; each of
    their novels is a folder beneath it (an author with several novels gets
    sibling novel folders); the EPUB(s) live inside the novel folder. A missing
    author maps to an `Unknown Author` folder. Every path component is
    sanitized.
  - One EPUB per novel by default: `<novel>.epub` inside the novel folder.
  - **Optional volume-splitting** (`split_every_chapters`): a single
    2,500-chapter EPUB is large and can bog down e-readers. Splitting produces
    `<novel> - Vol 01.epub`, `Vol 02`, ... inside the same novel folder; on
    append only the last, in-progress volume is rewritten.

- **Metadata comes from each site's own markup or API.** Title, author, cover
  URL and the status hint are stored on the novel, plus genre where the adapter
  captures it (novgo, chikari, freewebnovel). The cover is downloaded and embedded at
  export (see "EPUB cover embedding" under Resolved).

## Configuration

- **Global `config.ini`** (flat key=value; `rust-ini` or `configparser`)
  generated with defaults. **Per-novel overrides live in the DB** so one novel
  can differ without config sprawl.
- Settings actually generated (see `core::config`): `output_dir`,
  `request_delay_ms`, `poll_interval_minutes`, `retention_days`,
  `quiet_grace_days`, `auto_export`, `auto_append`, `split_every_chapters`.
- Deliberately *not* config keys: `keep_raw_for_ongoing` is implicit (retention
  only ever touches *Likely complete* novels, so ongoing novels always keep their
  working set); `user_agent` is a fixed browser UA in code; `log_path`/verbosity
  await a logging pass (see Observability / Still open).

## Observability

Because the sync runs unnoticed, it must be inspectable. **Partially implemented:**

- `subs` shows each novel's derived state, per-source last-seen chapter, and a
  pending-export flag. Sync/fetch print warnings and state transitions to stderr.
- **Not yet built:** a dedicated `status` command (last sync time, recent errors
  across the whole library) and a persistent log file at `log_path`. A windowless
  scheduled run discards its stderr, so a log file is the main gap for debugging
  background runs. Deferred (see Still open).

## Status of deferred items

### Resolved

- **Second source (freewebnovel).** Validated the `Source` trait as a
  hand-written adapter (AJAX ToC -> discovery generates sequential chapter URLs
  from `data-total-chapters`; title from the chapter page; word-form status) and
  the `Fetcher` trait as a second tier (see Fetching for the curl rationale).
  Shared extractors are reused, so the storage/sync/export pipeline was unchanged.
- **Third source (lightnovelworld).** A second hand-written adapter for a
  JS-rendered ToC. Metadata comes from page elements (`h1.novel-title`,
  `p.novel-author`, `.status-badge`), not `og:novel:*`; the author is the text of
  `p.novel-author` minus the "Author:" label (authors with a profile page nest an
  `a.author-link`, but link-less authors are plain text, so reading the element's
  text handles both); discovery generates
  sequential `/novel/<slug>/chapter/<n>/` URLs from the count in `og:title`;
  content is `#chapterText`. Runs on Tier 1 (reqwest) — it doesn't
  fingerprint-block, unlike freewebnovel. Its `data-protected` flag is JS
  copy-blocking, not server-side obfuscation; prose is plain `<p>` text with no
  decoys observed (checked several chapters). Reuses `parse_chapter_body`,
  `parse_status_hint`, and `clean_chapter_title`.
- **Fourth source (royalroad).** A third hand-written adapter. Discovery parses
  the `window.chapters` JSON array embedded in the fiction page (serde_json —
  1-request, whole list), since chapter URLs use non-sequential DB ids. Metadata
  from `<title>`/`twitter:creator`/`og:image` and a status `span.label`. The
  notable bit is **decoy-paragraph filtering**: RoyalRoad marks a
  randomized-per-request class `display:none` in a `<style>` block and gives the
  decoy `<p>`s that class, so the adapter collects the hidden classes and skips
  matching paragraphs (unit-tested; live pages sometimes define the class without
  injecting a decoy). Started on Tier 1 (reqwest) and moved to Tier 2 (curl) in
  November 2026, when Cloudflare began challenging every Tier-1 request.
- **Fifth source (scribblehub).** A fourth hand-written adapter and the hardest.
  Cloudflare 403s the curl tier unless it sends a *full* browser header set
  (`Sec-Fetch-*`, `sec-ch-ua*`, `Upgrade-Insecure-Requests`) **and** a `Referer`;
  both were added to `CurlFetcher::get` (the `Referer` fix was what finally let
  chapter pages through). The ToC is a WordPress `admin-ajax.php` **POST**
  (`action=wi_getreleases_pagination&pagenum=N&mypostid=<id>`), which forced a new
  `Fetcher::post` method — default-erroring on tiers that don't support it, real
  only on `CurlFetcher` (form-encoded `-X POST --data`). Pages are 15 chapters,
  newest-first (`a.toc_a`); an out-of-range page returns 403, so the adapter
  derives the page count from the total (`span.cnt_toc`) and stops paging at it
  rather than probing past the end. Chapter URLs use non-sequential ids and the
  "Chapter N" labels don't track the count (prologues/interludes/side stories), so
  chapters are numbered by **position**, oldest-first (the newest-first pages are
  reversed). Series page yields `#mypostid` + total; metadata from `og:title`,
  `a[href*="/profile/"]`, `span.rnd_stats`, `og:image` (minus `noimagefound`);
  content `#chp_raw`. This adapter is what exercised the POST path in the Fetcher
  abstraction.
- **External config-driven profiles.** `SiteProfile` holds owned strings and
  exposes `chapter_marker` + `page_param`; generic sites are added via `.ini`
  files in `<config_dir>/profiles/` (required: name, host, content_selector).
  `profiles::all()` merges the built-in novgo profile with the loaded files; bad
  files are skipped with a warning; a `README.txt` self-documents; `vesper profiles` lists
  them.
- **Windowless scheduled task.** The task runs `wscript.exe sync-hidden.vbs`
  (`WScript.Shell.Run "<exe> sync", 0, False`), which hides the console. Keeps
  the no-password "only when logged on" task; uninstall removes the launcher.
- **Fallback content upgrade.** After gap-fill, `sync_novel` re-fetches any
  chapter held from a fallback that the primary now offers, replacing it with the
  primary's content and clearing its exported flag. Fires once after a lagging
  primary catches up; counted as `SyncReport.upgraded`.
- **Storage crate caveat.** Pinned `rusqlite = 0.31` (bundled SQLite) to dodge
  `libsqlite3-sys 0.38.1`'s unstable `cfg_select!` on Rust 1.92; the C toolchain
  itself was never the blocker. Revisit when the crate/toolchain catch up.
- **Status hints mapped**: word forms across sites (`ongoing`/`releasing` =
  Ongoing, `completed` = Completed; `hiatus`, `cancelled` and `dropped` stay
  Unknown) plus novgo's numeric `1`/`2`; default `poll_interval_minutes` = 60.

### Resolved (wrap-up pass)

- **EPUB cover embedding.** `build_epub` embeds an optional cover; export
  downloads it from `cover_url` best-effort (`download_cover`) and adds it via
  `add_cover_image`. Missing/blocked covers are skipped. Verified live.
- **Observability.** A `status` command (DB/log paths, per-novel state, last
  completed sync, recent log tail) and a log file (config `log_path`) that the
  background sync appends to — its stderr is discarded, so the log is the trail.
  Log lines are stamped with local wall-clock time (e.g. `2026-07-17 21:39:12`)
  via `chrono::Local` in the CLI — local so the log reads naturally, with the OS
  handling DST (which is why this isn't hand-rolled: local time needs the tz/DST
  rules a date crate provides). `chrono` was already in the tree transitively (via
  `epub-builder`), so wiring it up as a direct CLI dep (feature `clock` only)
  added no new crates; `core` itself stays free of any direct date-crate dependency.
- **Reduced poll cadence.** Config `likely_complete_recheck_days` (default 7);
  the all-subscriptions sync skips a LikelyComplete novel re-checked within that
  window. Activity reverts it to Live and resumes normal cadence.
- **auto_append.** Verified live: backfill -> Live (auto_export) -> delete a
  stored chapter -> re-sync fetches it and auto-appends, with no state change.
- **Linux/macOS `ServiceManager`.** systemd-user (`.service` + `.timer`) and
  launchd (plist + `StartInterval`) impls added, and **verified in GitHub Actions**
  (ubuntu + macos runners): they compile and type-check, and the actual
  `service install` / `status` / `uninstall` round-trip succeeds — systemd
  reports `timer is enabled`, launchd reports `loaded: com.vesper.sync`, with the
  unit/plist files written and removed. The unit/plist *content* is also
  unit-tested on every platform.
- **Cross-platform process lock.** The single-instance sync guard originally only
  took a real lock on Windows (`share_mode(0)`); the non-Windows branch opened the
  file but never locked it, so overlapping `sync` runs would *not* skip on
  Linux/macOS — the exact platforms where the systemd timer / launchd agent can
  re-fire mid-backfill. Replaced with a cross-platform advisory lock via `fs2`
  (`LockFileEx` on Windows, `flock` on Unix); a unit test asserts a second
  acquisition of a held lock is refused (runs on all platforms, incl. CI).
- **`curl` on Linux.** The Tier-2 fetcher shells out to system `curl` (bundled on
  Windows 10+ and macOS, present on most Linux). On a minimal Linux install it may
  be absent; a missing binary now surfaces an actionable "install curl" error
  instead of a bare spawn failure. Only the three curl-tier sources (freewebnovel,
  royalroad, scribblehub) need it; the others run on Tier-1 reqwest.
- **404 gaps no longer wedge a novel (and are surfaced, not hidden).** Adapters
  that *generate* chapter URLs from a count (lightnovelworld, freewebnovel) produce
  a contiguous `1..N`, but real id sequences have holes: lightnovelworld's
  `/chapter/N/` 404s where chapters were deleted/merged (observed live — e.g. one
  novel's URL 190 is a hard 404 between healthy 189 and 191). The old completion
  rule required *every* `1..N` stored, so a single dead URL kept the novel
  Backfilling forever, which meant it never hit the Backfilling→Live transition
  that triggers `auto_export` — the real symptom was "8 novels backfilled but only
  5 produced EPUBs." Fix: the fetchers return a typed `NotFound` on 404/410
  (distinct from transient 5xx/timeout, which still retry); a number that 404s
  from every source is recorded in a `chapter_gaps` table and counts as
  "accounted for" (`target ⊆ have ∪ gaps`), so the novel completes and exports.
  Crucially the gap is **made visible**, not silently skipped (logs are debug-only
  and most users never read them): `subs`/`status` list the gap count + numbers, a
  manual `fetch`/`sync` prints a note, the sync log records it, and the EPUB gains
  a front "Missing Chapters" page naming the absent numbers. Gaps are re-probed on
  later full walks and can be gap-filled from a fallback — adding a source to a
  gapped novel re-opens its backfill for exactly that. Verified end-to-end on a
  real library: three wedged novels (1, 2, and 10 holes) went Live and exported,
  each EPUB carrying its notice page.
  - **Refinement after live use (the "messy sync output").** Once those novels got
    a freewebnovel fallback that *filled* the holes, sync spewed contradictory
    noise: for each hole, the fetch pass logged the primary 404 (before silently
    succeeding from the fallback), then the content-upgrade pass logged the *same*
    404 again trying to upgrade the fallback chapter back to the primary — which is
    a permanent hole, so it would re-fail every sync forever. Fix: a gap now means
    "the **primary** 404s this number" (recorded even when a fallback fills it), the
    upgrade pass **skips** numbers that are primary-gaps, and re-probing a known gap
    is silent. User-facing surfaces show only *unfilled* gaps
    (`store::unfilled_gaps`), so a fallback-filled hole is no longer reported as
    missing (no false EPUB notice, no `subs` gap line). Added `subs --gaps` to list
    only novels with still-missing chapters.
- **Metadata refresh (`vesper refresh`).** Novel metadata (author, cover, genre,
  status hint) is captured once at subscribe time, so anything missing or wrong
  then stays that way. `refresh` re-fetches it from the primary source and updates
  the row (title and chapters untouched) via `Store::update_novel_meta`. Motivated
  by a real miss: lightnovelworld's author was read from `a.author-link`, which is
  absent for authors without a profile page (their name is plain text in
  `p.novel-author`), so such novels became "Unknown Author"; the adapter now reads
  the element text, and `refresh` fixes already-subscribed novels. Also useful for
  a status flip (Ongoing→Completed) or an upstream cover change. If the author
  changes, a re-export moves the EPUB under the corrected author folder. `refresh
  all` walks every subscription (one metadata request each) and reports which
  authors changed.
- **Subscribe won't fork a novel you already follow.** The design is one logical
  novel with ranked sources, added via `add-source` — but nothing stopped a user
  from `subscribe`-ing the same story from a second site, creating a duplicate
  novel row (the old guard only matched an *exact* case-insensitive title+author,
  which cross-site formatting differences slip past). `subscribe` now compares the
  fetched title against existing novels under a *normalized* key (lowercase,
  punctuation/whitespace stripped, via `util::normalize_title`) and, on a match,
  stops with a message pointing at `vesper add-source <id> <url>`; `--force`
  overrides for a genuinely distinct novel. Normalized matching catches the same
  title across sites, not a different translation — no universal cross-site id
  exists — but it removes the common accidental fork. `add-source`'s "different
  title" warning uses the same normalized compare, so a curly-vs-straight
  apostrophe (or any punctuation/spacing difference between sites) no longer trips a
  spurious warning. Also: the `<novel>` selector for id-or-title commands is an id
  *or the exact title* (quoted if it has spaces, since it's one arg); the help now
  says so and steers toward the id from `subs`.
- **Genre metadata.** Captured from `og:novel:genre` (novgo, freewebnovel) and the
  `genres` array in chikari's API, stored on the novel, emitted as EPUB
  `dc:subject`. lightnovelworld leaves it `None` (genre is only in its JSON-LD,
  which we don't parse), as do royalroad and scribblehub.

- **Injected site adverts (`vesper scrub`).** freewebnovel salts chapter text
  with promo lines, either as their own paragraph or appended to a real one.
  Detection is structural and starts from the site name, walking back over the
  preposition to the capitalised word the injected sentence begins on. It does
  **not** key on a sentence break: the mark lands after a full stop, a bracket,
  an ellipsis, an em dash, or nothing at all. No length threshold and no
  repeat-count heuristic either, since both would eat author's notes and the
  "Thanks for reading..." lines that legitimately repeat across a novel.
  `freewebnovel` is stripped wherever it occurs, because no story says it;
  `empire` (a sister site) additionally needs a pitch, must end the paragraph,
  and counts only in lower case, since novels are full of an in-story "Empire"
  that prose continues past. Even that leaves one real false-positive class:
  "The road to empire." has a mark's exact shape, because English writes that
  noun without an article. So the `empire` pitch must also open with one of the
  nine words the site actually uses (Continue, Discover, Enjoy, Experience,
  Explore, Find, Read, Stay, Your). That trade is deliberate: a pitch wording we
  haven't seen gets missed until the list grows, and the next `scrub` takes it,
  whereas a sentence eaten out of a chapter is silent and permanent.

  The site then escalated, and the matcher had to stop reading characters. It
  now folds each paragraph (NFKD, combining marks dropped, lower-cased,
  punctuation as a word break) and matches on that, keeping an index map back to
  the original. That covers the styled-Unicode domains it started emitting in 98
  interchangeable spellings, a letter-spaced `f r e e w e b n o v e l. c o m`
  appended to dialogue, a bare `.Côm` with the name gone, and copies missing
  their first letter. Literal matching cannot keep up with that and should not
  come back.

  Two lessons here, both expensive. The first cut keyed on "sentence break, then
  a space", and the library scan that validated it was written from the same
  idea: they agreed exactly, 186 for 186, and were blind to the same 8. So
  **validate with a check that doesn't share the matcher's assumptions.** That
  is still not sufficient: the obfuscation fix shipped a walk-back that
  swallowed real clauses ("What's going on") whenever the word before the domain
  was a preposition, and the audit's "does this removal name the site" flag
  passed it, because the removal did contain the domain. So **read the removal
  list, don't just check the flag.** Reading it produced the rule that the pitch
  only comes along when it opens with one of the site's own eleven pitch words.
  That first pass removed 2,690 marks across 2,689 of 21,588 chapters.

  Then marks turned up again, and they were not only freewebnovel's. chikari's
  text came from lightnovelworld, which had scraped it from other aggregators,
  so it carries their marks: panda-novel, lightnovelpub, novelfire,
  eaglesnovel, allnovelfull, a leak group's Telegram and "Buyers Club" Discord
  lines, and freewebnovel's own in small capitals. Some freewebnovel novels
  carry myboxnovel and newnovel marks the same way. The new tricks were
  lookalike letters NFKD does not fold (small capitals, Greek `ν` for `v`,
  Cyrillic `с` for `c`), names cut up with slashes and `[.]`, and pitches whose
  domain an earlier scraper had already removed, leaving "For more, visit
  [.]com" or just "For more, visit:". So the matcher moved out of the
  freewebnovel adapter into its own `promo` module, chikari runs it at fetch
  time as well, and folding gained a lookalike table. A site name split across
  words still needs evidence before it counts (a TLD after it, letter-spacing,
  styled letters, or no whitespace in it), because "a light novel published"
  folds to the same letters as a domain.

  The third lesson came out of validating that. The scrubbed copy got a sweep
  that keyed each paragraph on its first match, and its "more chapters" bucket
  was read from a sample. Thirty leak-group lines sat in that bucket behind
  ordinary author's notes ("two more Chapters will be posted soon"). So **read
  every hit, not a sample.** Current state, against a copy taken before this
  round: 535 removals across 396 of 30,754 chapters, 51 distinct folded
  wordings, nothing added to any chapter, and a sweep of the scrubbed copy that
  folds with Python's own Unicode names finds only prose.

  The adapters filter at fetch time, and because a stored chapter is never revisited,
  `core::scrub` does the same over text already saved — a local DB pass rather
  than thousands of requests to re-download prose that is already right apart
  from one line. It writes through `store::update_chapter_body`, which leaves
  `source_id` alone: the source did supply the chapter, and re-attributing it
  would hand the content-upgrade pass work to redo.
- **One-off download (`vesper fetch <url>`).** A URL no subscription holds is
  downloaded and written straight to an EPUB, storing nothing. The database
  earns its keep for a novel being followed (resume, delta sync, appends), and
  none of that applies to a finished novel someone wants as a file once;
  subscribe/fetch/unsubscribe was three commands and a pile of rows to get one
  book. A URL that *is* subscribed behaves exactly as before, so the shortcut
  can't quietly bypass the library. EPUB writing is shared with the library
  export (`write_epubs`), so volume splitting works the same either way.

### Decided against (for now)

- **zstd compression of stored text.** A chapter is ~5–8 KB compressed and a
  whole library is a few GB; compression would add a dependency plus read/write
  and migration complexity for marginal gain. Revisit only if image support or
  very large libraries change the calculus.
- **Disambiguating same-site duplicate source names.** Two sources on one site
  show the same profile name in `subs`/progress, but the URL shown beside each
  already disambiguates them and the real use case is cross-site (distinct
  names). Not worth special-casing the contrived same-site scenario.
- **Passing Cloudflare's JavaScript challenge.** For a week in September 2026
  novgo.net put a Cloudflare managed challenge in front of every page: plain
  requests, the curl tier's full browser header set and the real adapter all got
  a 403 with `cf-mitigated: challenge` and the "Just a moment..." page, and only
  `robots.txt` loaded. Neither fetch tier can pass that, so the profile was
  dropped rather than build the browser-based third tier for one site. A week
  later the challenge was gone and the profile came back. If a site does this
  again, drop it again: a mitigation the operator can toggle is not worth a
  browser dependency.

### Still open

- Tune the hardcoded-ish defaults (`quiet_grace_days`, `likely_complete_recheck_days`)
  if real-world usage suggests better values — all are config-exposed now.

Everything else on the original roadmap is implemented and verified (CI runs the
suite on ubuntu/macos/windows on every non-doc push; see `.github/workflows/`).
