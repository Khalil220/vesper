# CLAUDE.md

**Vesper** — a Rust tool that crawls webnovel sites, downloads chapters, and
packages them into EPUBs. One binary: a CLI plus the same binary run as a
scheduled background sync. `DESIGN.md` has the architecture and rationale;
`README.md` has the user-facing command reference. This file is the short
rules-of-the-road.

## Load-bearing constraints (don't re-litigate — see DESIGN.md for why)

- **One binary, Cargo workspace:** a `core` lib crate plus a single binary with
  subcommands. The background "service" is the same binary in a sync mode, not a
  separate program.
- **Background sync = scheduled invocation, not a resident daemon.** Zero
  memory when idle. Service management sits behind a per-OS trait (Task
  Scheduler / systemd user timer / launchd, all per-user, no elevation). A
  process lock per run prevents double-fire.
- **SQLite (WAL) is the single source of truth**, in `%LOCALAPPDATA%` (via
  `directories::data_local_dir`) — **never roaming `%APPDATA%`**. Store cleaned
  text/XHTML, not raw HTML.
- **Multi-source by design.** A `Source` trait abstracts each site; a generic
  config-driven adapter handles the server-rendered + CSS + `?page=N` case, so
  such sites are declarative profiles, no recompile (novgo is the built-in one;
  users add `.ini` files). Hand-written adapters for the rest. URL-to-source
  resolves by host.
- **One logical novel, multiple ranked sources** (not per-source
  subscriptions). A novel has a primary source plus optional fallbacks — one
  novel => one EPUB. `subscribe` blocks when the title matches an existing
  novel under a *normalized* comparison (case/spacing/punctuation-insensitive)
  and points at `add-source`; `--force` overrides. **Active fallback:** sync
  gap-fills chapters the primary lacks from fallbacks by priority; primary is
  authoritative for content. Schema: `novels` / `sources` / `chapters`.
- **Novel ids are permanent handles, never reused.** They're what the user
  types (`vesper export 14`) and what the sync log records, so a recycled id
  would silently retarget a command at a different novel. `novels.id` is
  `AUTOINCREMENT` for exactly that reason — a plain rowid is `max(id)+1` over
  *surviving* rows, which hands the highest id to the next subscription once
  it's deleted. Unsubscribing leaves a permanent hole in the numbering; that's
  intended, not something to compact.
- **Tiered fetcher behind a trait.** Tier 1 = `ReqwestFetcher` (browser UA +
  headers). Tier 2 = `CurlFetcher` (shells out to system `curl`; GET and form
  POST), for hosts where Tier 1 gets challenged (freewebnovel, scribblehub,
  royalroad).
  `build_source` picks tier + adapter per host. Escalate further only if a
  site needs it.
- **Adaptive, per-host politeness:** modest delay + jitter, one request in
  flight per host, back off on 429/503, honor `Retry-After`, resume-on-disk.
  Parallelism only across distinct hosts. **No proxy-rotation / ban-evasion.**
- **Completion detection — don't trust the label.** The site status field is a
  *hint*; observed activity is authoritative. New chapters observed => Ongoing,
  overriding any "completed" label. The label only lowers poll cadence; never
  stop polling until unsubscribed. Hiatus != completed.
- **404 gaps don't wedge completion.** A `chapter_gaps` row means the
  **primary** source returned a permanent 404 (`fetch::NotFound`, distinct from
  transient 5xx/timeout) for that number. It counts as accounted for (`target ⊆
  have ∪ gaps`) so backfill can finish instead of hammering a dead URL forever.
  The gap is recorded **even when a fallback fills the chapter** — that's what
  stops the content-upgrade pass from re-fetching the dead primary URL every
  sync. User-facing surfaces show only **unfilled** gaps
  (`store::unfilled_gaps`): `subs`/`status` list them, and the EPUB gets a
  front "Missing Chapters" page. Re-probing a known gap is silent. Only
  *URL-generating* adapters (freewebnovel) produce these: an adapter that reads
  the site's real chapter list (chikari, royalroad, scribblehub) never asks for
  a number the site doesn't have, so it yields no gaps at all. Prefer reading a
  list over generating a range whenever the site offers one.
- **A stored chapter is never revisited, so a bad one needs an explicit
  repair.** `insert_chapter_if_absent` is `OR IGNORE`: once a chapter is
  stored, no amount of syncing will correct it. Hence
  `store::update_chapter_title` for titles and `core::repair` (`vesper repair`)
  for bodies. The case that motivates the latter: a gated site serves a short
  "log in to keep reading" placeholder with an ordinary 200, so the fetch
  succeeds and the placeholder becomes the chapter's text. **Detect those on
  the placeholder's wording, never on length alone** — a real between-arcs
  author's note runs a few hundred characters, and length-based detection would
  silently destroy it (there is a test pinning exactly that). Validate the
  replacement too: refuse incoming text that is itself a placeholder, or that
  is no longer than what is stored, so repairing against a still-gated source —
  or re-running it while a site is having a bad day — can't overwrite good
  prose. `repair` tries every attached source in priority order and falls
  through on a rejected answer, so a gated primary still gets repaired from a
  fallback that has the real text. **Sync's content-upgrade pass carries the
  same guard**, and must: a chapter repaired from a fallback is
  fallback-attributed, so the upgrade pass re-fetches it from the gated primary
  next sync and would overwrite the real text with the placeholder — silently
  undoing the repair. A placeholder from the primary is recorded as a gap
  instead (the primary genuinely cannot provide that chapter), which also stops
  it being retried every sync; the chapter is stored, so `unfilled_gaps` never
  shows it to the user.
- **Site adverts are matched on a *folded* copy of the paragraph, never on the
  literal characters.** The sites obfuscate their marks, so `promo::strip_promo`
  folds each paragraph first (NFKD via `unicode-normalization`, combining marks
  dropped, lower-cased, punctuation treated as a word break, plus a lookalike
  table for what NFKD leaves alone: small capitals `ᴄᴏᴍ`, Greek and Cyrillic
  letters `eαglesnᴏνel`, `сoМ`, and `0` for `o`) and keeps an index map back to
  the original so removal stays exact. One rule then covers every form seen:
  ASCII (`Enjoy more content from freewebnovel`), styled Unicode
  (`𝐟𝐫𝕖𝗲𝘄𝚎𝗯𝕟𝐨𝕧𝐞𝚕.𝕔𝕠𝐦`, 98 spellings since each copy picks different style
  blocks, including the irregular letterlike holes), small capitals
  (`ꜰʀᴇᴇᴡᴇʙɴᴏᴠᴇʟ.ᴄᴏᴍ`), letter-spaced (`f r e e w e b n o v e l. c o m` after
  real dialogue), split (`Updates by Freewebnovel. com`), hyphen-broken
  (`Continue -reading on ...`), slashed (`lig/htno/v/elpub[.]com`) and
  **missing its first letter** (`reewebnovel.com`), which is why the needle is
  `reewebnovel`. Do not go back to literal matching; the next trick is a style
  block away. The freewebnovel and chikari adapters run it at fetch time and
  `core::scrub` (`vesper scrub`) runs it over stored text.
  - **It is not only freewebnovel.** chikari's text came from lightnovelworld,
    which had scraped it from aggregators, so chikari chapters carry their
    marks too, and so do some freewebnovel ones. `SITES` lists every name
    observed: freewebnovel, panda-novel, pandasnovel, lightnovelpub,
    lightnovelworld, lightsnovel, novelfire, novelphoenix, eaglesnovel,
    myboxnovel, allnovelfull and newnovel. A needle can be shorter than the name
    (`pandanov`, because one copy writes `pαпdα-ňᴏνê|`; `andasnovel`, because
    one drops the `p`), and the match runs on to the full name when it is there.
    Up to two short junk words glued between the name and its TLD go with it
    (`pαndα\`noν?1--сoМ`, `eaglesnov?1,сoМ`).
  - **A name split across words needs evidence** or it is prose, since folding
    joins words and "a free web novel" or "a light novel published" would read
    as a domain otherwise. Evidence is one of: a TLD right after it, every word
    two letters or fewer (letter-spaced), a styled or lookalike letter in it, or
    no whitespace anywhere in it (`novel~fire~net`) other than a plain hyphen.
    The hyphen exception exists because panda-novel also swaps its name in for
    "webnovel" inside sentences ("spoiled by panda-novels", "Some panda-novel
    addicts believed..."). Cutting the whole word breaks the sentence, so
    `BRANDS_ON_NOVEL` removes only the `panda-` and leaves "novels". Across
    30,768 stored chapters "panda-novel" never appears as the author's own
    word, and if it ever did the cost would be "the novel she wrote", not a lost
    sentence. Names that are ordinary phrases
    (`newnovel`, `allnovelfull`, `lightnovelworld`) need the TLD regardless. A
    TLD only counts when it is whole words (`c/om`, `c.o,m`), so "reading a
    novel. Compared to" stays.
  - **Lead-ins, tails and dangling pitches come from observed wordings only**
    (`LEAD_INS`, `TAILS`, `DANGLING_PITCHES`): "For more, visit", "The most
    up-to-date novels are published on", "for a better experience", "to read,
    pls" and the rest. A lead-in stops at a sentence break, so "Come visit.
    𝐟𝐫𝐞𝐞..." keeps "Come visit." A lead-in followed by a dotted or styled TLD
    is a mark even with the name gone (`For more, visit [.]com`). A dangling
    pitch ("For more, visit:") must start a sentence and end the paragraph with
    nothing but a colon after it.
  - **The leak group's lines go too** (`More chapters in Discord server "Buyers
    Club for Webnovels" ...`, `OR Telegram: https://t.me/+...`, `(More chapters
    in Buyers club for TMT)`), keyed on "Buyers Club" or a private `t.me/+`
    invite at the start of a sentence. An author's own Discord or public
    Telegram channel stays, as does "two more Chapters will be posted soon".
    The same goes for one aggregator's "you are reading on our content copy
    site ... to support us" note.
  - **An opening quote only goes with a mark when its partner closes the
    mark.** Otherwise `test-"The latest_epɪ_sodes are on_the NovᴇlFirenᴇt`
    would take the dialogue's closing quote with it. A cut doesn't leave a space
    before a closing quote either, and a remainder that is dialogue punctuation
    alone (`"..."`) is kept as a paragraph.
  - **The pitch only comes along when it opens with one of `PITCH_OPENERS`**
    (Continue, Discover, Enjoy, Experience, Explore, Find, Read, Stay, Your,
    Updates, Please). Otherwise only the domain goes. Without that guard the
    walk-back eats prose whenever the word before the domain happens to be a
    preposition: it took "What's going on" and "Then someone stepped through"
    with it, both now pinned by tests.
  - **A pitch ending in a bare TLD is a mark even with no name**
    (`Explore more stories with .Côm`), as is one naming another site
    (`Updates by vipnovel.com`): preposition, optional `novel`-ish word, then
    `com`/`net`/`org` at the paragraph end. `discord.gg` in a translator's note
    is neither, which is the point of the TLD list.
  - **`freewebnovel` is removed wherever it appears**, pitch or no pitch: no
    story says the word, so a bare `‘Freewebnovel.com*’` dropped between two
    sentences is still the site talking.
  - **`empire` (a sister site) needs a pitch *and* must end the paragraph**, and
    **only counts in lower case**. Prose is thick with an in-story "Empire" and
    says "with empire forces" mid-sentence; the mark stops at the word.
  - **The `empire` pitch must open with one of `PROMO_OPENERS`** (Continue,
    Discover, Enjoy, Experience, Explore, Find, Read, Stay, Your). Without that
    list, "The road to empire." is indistinguishable from a mark by shape alone:
    capitalised word, lowercase words, preposition, bare lower-case `empire`
    ending the paragraph, which is how English writes that noun. Keep the list
    to wordings actually observed. A missed advert is cosmetic and the next
    `scrub` takes it; eaten prose is silent and permanent.
  - A chapter that is *nothing* but marks keeps its text. Losing the advert is
    not worth losing the chapter.
  - Don't switch this to a length or repeat-count heuristic: "Thanks for
    reading..." and "Author's Note: ..." repeat across hundreds of chapters and
    belong to the author.
  - **Validate with a scan that doesn't share the matcher's assumptions, then
    read the list.** Twice now the assumption-sharing scan agreed with the
    matcher and both were wrong together: a "sentence break, then a space" rule
    plus a scan written the same way scored 186 for 186 while missing the same
    8 marks, and the literal-character rule missed 2,690 obfuscated ones. The
    blind check is "every occurrence of a site name anywhere in the folded
    text", folded by something other than the matcher (Python's `unicodedata`
    character names work). `cargo run -p vesper-core --example promo_audit --
    <library.db>` replays the matcher over a library, groups removals by folded
    form and flags any that doesn't name a site. **Its flag is not enough on its
    own:** the prose-eating walk-back passed it, because the removal did contain
    the domain. Read the grouped list. Then scrub a copy (`--apply`, which
    refuses the live library) and run the blind scan over the result, reading
    **every** hit: a sweep that keyed each paragraph on its first match and was
    read from a sample hid 30 leak-group lines behind ordinary "more chapters"
    prose. Current numbers against a copy taken before this round's scrub (it
    had already had the freewebnovel-only one): 535 removals across 396
    of 30,754 chapters, 51 distinct folded wordings, longest 133 characters,
    326 whole paragraphs dropped and 209 edited, nothing added to any chapter.
    The blind scan of the scrubbed copy finds only prose.
- **webnovel.com's annotation tags are unwrapped and their notes kept.**
  The aggregators copied webnovel's paragraph comments as escaped text, so
  freewebnovel and chikari chapters can hold `<anno data-annotation-id="..."
  data-title="TEXT">TEXT1</anno>` and, as the chapter's last paragraph,
  `<annotations style="display: none;">the author's note</annotations>`.
  `annotation::strip_annotations` runs at download (`source::paragraph_texts`
  and chikari's `body_paragraphs`) and over stored text in `scrub`. The `1` is
  the comment count glued onto the passage, and it can't be told apart from the
  text's own digits ("DEFCON 21" is "DEFCON 2"), so the passage is the inner
  text cut at the length of `data-title` with its tags removed and entities
  decoded. The site doesn't escape quotes inside `data-title`
  (`data-title=""..."">`), so the open tag ends at its first `">`. A title
  that still doesn't line up loses only a trailing count of one to three
  digits. The older form has no `data-title` and no count, and is only
  unwrapped. The note becomes a closing `Note: ...` paragraph with its `<li>`
  items joined; notes the site ran together stay that way ("60Reminder"),
  since there is nothing to split them on. On the library: 51 tags and 37
  notes in 48 chapters, matching an independent scan exactly.
- **Refetch overwrites; it never deletes.** `refetch` re-downloads stored
  chapters and replaces their text, which is the escape hatch for a site that
  changed one after we saved it. Sync can't see those: a stored chapter is
  never revisited. It deliberately has no delete path. When these sites fix a
  chapter that came out duplicated, truncated or scrambled, they **edit the
  body in place** and the number stays where it is. Chapters do get deleted
  sometimes, leaving holes in the numbering, but the numbering is **never
  compacted** afterwards, so nothing shifts underneath a stored chapter.
  Verified on chikari: the-primal-hunter still lists 1395 chapters over
  1..1396 with its hole at 1201 intact, and supreme-magus keeps all seven of
  its holes. A `--drop-missing` flag existed briefly for a renumbering
  scenario that those measurements rule out, and was removed. Don't re-add one.
  A source listing
  fewer chapters than the library holds is normal (a novel migrated from
  another site keeps chapters the new one never had), so "not in the list"
  is not evidence of anything. A target the sources list but nobody could
  serve puts the novel back to `Backfilling`, since a delta check would skip
  straight past a mid-range hole.
- **Promotion re-attributes, and is never automatic on failure.** Making a
  fallback primary (`store::promote_source`, `vesper set-primary`) renumbers
  priorities *and* re-attributes the old primary's chapters to the promoted
  source. Skipping that re-attribution makes every stored chapter an upgrade
  candidate (`chapters_from_other_sources`), so the next sync re-downloads the
  whole back catalogue — the same storm the in-place site move avoids. Sync
  does **not** promote on its own: at one pass a transient outage is
  indistinguishable from a site being dropped, and flipping content authority
  and back costs a full re-download each way. A dead primary already costs
  nothing but a warning, because `sync::discover` skips a failed source and the
  fallbacks still fetch. The migration is the one place promotion happens
  automatically, because the site *said* which novels it dropped.
- **Sites move; subscriptions follow them in place.** When a site relocates
  (lightnovelworld -> chikari.moe), the fix is a one-shot migration that
  **repoints the existing `sources` row** (`store::repoint_source`), not a new
  source row. Keeping the same `sources.id` keeps every stored chapter
  attributed to it, so nothing is re-downloaded and priorities are untouched;
  adding a new primary instead makes the content-upgrade pass re-fetch the
  whole back catalogue for identical prose. A move is only applied once the new
  site *confirms* the novel (slug, else exact normalized-title search) — a slug
  that resolves to a different novel is refused, and an unreachable site is
  never read as "not there": the marker stays unset and it retries next launch.
  Migrations live in `core::migrate`, are guarded by a key in the `meta` table,
  and run from `main()` before the command — but only for commands that touch
  the library. **Repointing is only safe because the two sites share a chapter
  number-space**; verify that with `examples/live_migration` before relying on
  it for the next move.
- **Retention resolves delete-vs-append:** ongoing novels keep chapters in the
  DB (append = regenerate-from-DB); only *Likely complete* novels (labeled
  complete AND quiet for the grace window AND exported) get purged. Never on
  the label alone; never an un-exported chapter. Revival re-hydrates.
- **A pruned chapter is accounted for, not missing.** `apply_retention`
  records every number it deletes in `pruned_chapters`, and sync counts those
  like stored ones. Without that record, the next recheck of a likely-complete
  novel saw an empty chapter list and downloaded the whole book again, every
  time, which undid the prune and cost a full crawl per finished novel every
  few months. Sync restores pruned chapters only when the novel needs them: a
  genuinely new chapter (revival, which forces a full walk to find them) or a
  state other than likely complete, so a restore cut short carries on next
  run. `vesper fetch` on a pruned novel asks for them explicitly by moving it
  back to live. Inserting a chapter clears its record; restored chapters are
  counted in `SyncReport.restored`, apart from `newly_fetched`, so they never
  read as new.
- **Vesper updates itself only when asked.** `vesper update` (`core::update`)
  reads GitHub's latest release, refuses anything not newer than the running
  version, downloads this platform's asset (the bare `vesper.exe` on Windows,
  the binary out of the tarball elsewhere), runs it with `--version`, and only
  then swaps it in at `current_exe()`, so the scheduled task's launcher keeps
  pointing at the right file. Windows can't overwrite or delete a running exe
  but can rename it, so the old one becomes `vesper.exe.old`, starts the new
  one with the hidden `finish-update` command (`update::hand_over`, no console,
  output discarded) and exits; the new one retries the delete for up to ten
  seconds until the old process has gone. **Every future version must keep
  `finish-update`**: it's what the previous version calls. A version that
  lacks it only costs the immediate cleanup, because every launch also tries
  to delete `vesper.exe.old`. Don't swap the hand-over for a `cmd /c ping &
  del` one-liner: that's the classic malware self-delete. Unix renames over
  the running file and needs none of this. It holds the sync lock. Sync never
  installs anything: a bad release would break every background sync with
  nobody watching, and migrations only go forward, so going back isn't clean.
  What sync does instead is ask once a day (`update::check_due`, keyed in
  `meta`, off with `check_for_updates = false`) and save the latest version,
  which `vesper status` reports when it's newer. A failed check only logs.
  Asset names must match `.github/workflows/release.yml`; a test pins them.
- **The mark of the web is reported, never removed.** A browser download of
  `vesper.exe` carries a `Zone.Identifier` stream (ZoneId 3 or 4), and
  SmartScreen then blocks the scheduled task's hidden launch. `service
  install` checks the exe it registers and `service status` checks the one
  the launcher VBS runs (`service::task_program`), and both say how to
  unblock it. Vesper doesn't delete the stream itself, because malware does
  exactly that and it would give Defender a reason to flag Vesper. A file
  written by `vesper update` never gets the mark, since only the downloading
  program adds it.
- **Auto-export via a Backfilling -> Live state machine**, not a chapter-count
  heuristic. `auto_export` and `auto_append` are separate toggles.
- **EPUB writes are atomic** (temp file + rename). A sharing-violation on
  replace means the file is locked -> mark export `pending`, retry next cycle.
- **An EPUB is never replaced by a shorter book.** `write_epubs` reads the
  chapter numbers already in the target file or volumes
  (`epub::chapters_in_epub`, from the `chapter_NNNNN.xhtml` entry names) and
  refuses a write that would drop any of them. Prune makes the EPUB the only
  full copy of a likely-complete novel, and when a revival restores its pruned
  chapters, a run cut short by `--limit`, a rate limit or an outage would
  otherwise export the partial set over the archive. An automatic export
  that hits this is marked pending and retried once the chapters are back.
  Every EPUB write goes through `write_epubs`; don't call `build_epub` around
  it.
- **Filename sanitization is mandatory** on Windows (strip `<>:"/\|?*`,
  trailing dots/spaces, reserved names).
- **Output layout: `<library>/<author>/<novel>/<novel>.epub`** (library
  defaults to `Documents/lightnovels`); volumes are `<novel> - Vol NN.epub` in
  the novel folder. See `core::paths`.
- Config: global flat `config.ini` (defaults) + per-novel overrides in the DB.

## Site quick reference

- **freewebnovel.com** (hand-written adapter, Tier 2 curl): AJAX/JS ToC (no
  scrapable pagination), so discovery reads `data-total-chapters` and generates
  sequential `/novel/<slug>/chapter-<n>` URLs from one request; chapter title
  from the chapter page `<title>`, which reads
  "Novel - Chapter N | Name | Free Web Novel" — the chapter name is usually
  pipe-separated, the **same** character as the site-name suffix, so strip the
  branding off the *end*; splitting on the first `|` eats the name and leaves a
  bare "Chapter N". Content `.txt`; metadata `og:novel:*`; status word form
  ("Completed"/"Ongoing"). **Injects promo lines into the prose and obfuscates
  them** (see the site-advert invariant above): styled Unicode letters, a
  letter-spaced domain, a split domain, a missing first letter, a bare `.Côm`,
  and occasionally a sister site (`empire`, `vipnovel.com`). Some novels it
  scraped from elsewhere keep that site's marks (`Reading on Mybo xno vel. com
  ,Please!`, `Read more on newn0vel. org`).
- **chikari.moe** (hand-written adapter, Tier 1): where lightnovelworld's novel
  library moved. A SvelteKit app whose chapter pages are **client-rendered**
  (the HTML for `/novels/<slug>/<n>` is an empty app shell), so there is nothing
  to scrape — but it publishes the JSON API its own front end calls, described
  at `/api/openapi.json`. Read that, not the HTML. `GET /api/novels/<slug>` =
  metadata (`title`, `authors[]` — prefer `role == "author"`, `cover_url`,
  `status`, `genres[]`); `GET /api/novels/<slug>/chapters?order=asc&limit=500
  &offset=N` = the real ToC (`limit` is **server-clamped to 500**, so page it);
  `GET /api/novels/<slug>/chapters/<n>/read` = one chapter, `body` being plain
  text with newline-separated paragraphs. **Discovery reads the list, never
  generates `1..=N`** — the numbering has holes (`latest_number` runs ahead of
  `stored_chapter_count` for about half the catalogue) that 404 on read, but the
  listing omits them, so this source yields **no 404 gaps at all**. Bodies carry
  literal inline markup (`<em>`, `<br>`, ...) that must be stripped, since EPUB
  paragraphs are XML-escaped; a stray `<` in dialogue is prose and must survive.
  chikari's import **dropped whitespace beside that markup**, so stripping bare
  welds words (`have a<strong>[+1]</strong>next`). A space goes back only
  between two *word* characters — never hugging punctuation, where the site is
  already right (`Vance</strong>'s`, `[Lv 2]</strong>,`) — and never in CJK,
  which separates no words with spaces. **Do not tune this against
  lightnovelworld's stored text**: it space-joined mechanically and carries its
  own artifacts (`Vance 's`, `[Lv 2] ,`), so matching it makes the prose worse.
  Some bodies are double-escaped JSON: after parsing, the text still holds a
  literal `\u003e` or `\u0026` (so "2/5 -\u003e 3/5"), which `parse_read`
  decodes, surrogate pairs included; a backslash that isn't a whole `\uXXXX`
  escape stays as written.
  Bodies also carry adverts from the aggregators lightnovelworld scraped them
  from (styled freewebnovel domains, panda-novel, lightnovelpub, novelfire and a
  leak group's Telegram lines), so `parse_read` runs the advert matcher too.
  Status words: `releasing` / `completed` / `hiatus` / `cancelled` / `dropped`.
  A `locked` chapter is early access — a *retryable* error, not a 404 gap.
  Chapter `number` is typed as a float; a non-integral one is skipped, never
  rounded into a neighbour's slot. Note a chapter's *displayed* label often
  differs from its canonical number ("Chapter 1176" at number 1200) — that also
  held on lightnovelworld, which is part of why the number-spaces line up.
- **lightnovelworld.org** (hand-written adapter, Tier 1) — **superseded by
  chikari.moe and shutting down**. It now 302s to `/site-notice/` (a merge
  announcement), so the adapter fails: Tier 1 follows the redirect and reports
  "could not read the chapter count" because the notice has no `og:title`
  count; the curl tier, which doesn't follow redirects, fails on the 302
  itself. Don't try to fix that — the site is frozen (its notice says updates
  are paused and it stays up only days), so chasing the redirect buys nothing.
  The adapter stays only so a lingering subscription resolves to something
  that fails with a real message. **It is not a usable fallback**, and per the
  notice the long tail of low-traffic novels was dropped rather than migrated,
  so those are not coming to chikari either.
  Its historical shape, kept because the migration reasons about it: JS-rendered
  ToC, so
  discovery reads the total from `og:title` ("… - N Chapters") and generates
  sequential `/novel/<slug>/chapter/<n>/` URLs. Metadata from page elements
  (`h1.novel-title`, `p.novel-author` — text after the "Author:" label, so
  authors without a profile link still parse, `.status-badge`) + `og:image` —
  NOT `og:novel:*`. Content `#chapterText`; `data-protected` is JS
  copy-blocking only (prose is plain `<p>` text, no decoys observed). **Its
  `/chapter/N/` id sequence has 404 holes** (deleted/merged chapters), so the
  generated 1..N range hits dead URLs — handled by the 404-gap logic above,
  not a bug.
- **royalroad.com** (hand-written adapter, Tier 2 curl): since November 2026
  Cloudflare answers Tier 1 with a 403 `Cf-Mitigated: challenge` on every
  page, homepage included, while the curl tier's header set gets a 200. Whole
  chapter list is a
  `window.chapters = [...]` JSON array in the fiction page (serde_json) —
  1-request discovery, but chapter URLs use non-sequential DB ids so the list
  must be read, not generated. Metadata: `<title>` (minus "| Royal Road"),
  `twitter:creator`, `og:image`, status from a `span.label`. Content
  `.chapter-inner`; **decoy paragraphs** are filtered — a `<style>` marks a
  randomized class `display:none` and decoy `<p>`s use it, so collect those
  classes and skip matching paragraphs.
- **scribblehub.com** (hand-written adapter, Tier 2 curl): the hardest source.
  403s without a full browser header set *and* a `Referer` (the curl tier
  sends both). ToC is a WordPress `admin-ajax.php` **POST**
  (`action=wi_getreleases_pagination&pagenum=N&mypostid=<id>`), 15/page,
  newest-first, `a.toc_a` links — an out-of-range page returns 403, so page
  count is derived from the total (`span.cnt_toc`) and paging stops at it.
  Chapter URLs use non-sequential ids and the "Chapter N" labels don't match
  the count, so chapters are numbered by **position**, oldest-first. Series
  page gives `#mypostid` + total; metadata `og:title` /
  `a[href*="/profile/"]` / `span.rnd_stats` + `og:image` (minus
  `noimagefound`); content `#chp_raw`. On 28 December 2026 Cloudflare answered
  the ToC POST and chapter pages with an interactive browser check
  (`Cf-Mitigated: challenge`) while series pages still loaded, so `subscribe`
  worked and `fetch` didn't. That was seen from one connection only. The
  fetchers name the check in their error (`fetch::status_error`); don't try to
  pass it.
- **novgo.net** (generic profile, the only built-in one): Cloudflare CDN-only,
  Tier 1. Server-rendered; ToC paginated `?page=N` (~50/page); chapter URLs
  `/<slug>/chapter-<n>-<slug>.html`; content `div#chapter-content.chapter-c`
  (strip `div.ads*`); metadata/cover `og:novel:*` + `og:image`; status "1"/"2"
  (the only site using the numeric form). For a week in September 2026 it sat
  behind a Cloudflare JavaScript challenge that no fetch tier passes and the
  profile was dropped; the challenge was lifted and it came back. If that
  happens again, drop it again rather than chase the challenge.

## Build / Test / Run

- Build: `cargo build`. Test: `cargo test` (unit tests live inline in `core`'s
  modules). `cargo test` does NOT rebuild the binary — run `cargo build` before
  invoking `target/debug/vesper.exe`.
- Full command reference: `README.md`. `<novel>` args accept an id or a title.
- DB + `sync.lock` live at `%LOCALAPPDATA%/vesper/data/`.
- Live smoke test: export a few chapters from a royalroad novel and validate the
  EPUB (unzip; check `mimetype` == `application/epub+zip`, `content.opf`, and
  that chapter XHTML holds real prose).
- Adapter parsing is only really provable against the live site — unit tests
  fix in whatever shape the fixture was written with, which is exactly how a
  wrong title parse survives. `cargo run -p vesper-core --example live_titles
  -- <novel-url> <n>...` fetches those chapters through the real adapter and
  fetch tier and prints the parsed titles. Network-bound, so it stays out of
  `cargo test`. Sample chapters from across a novel's range: freewebnovel
  formats its `<title>` inconsistently, so checking only chapter 1 proves
  little.
- The advert matcher gets the same treatment: `cargo run -p vesper-core
  --example promo_audit -- <path-to-library.db>` runs it over every stored
  chapter and reports each removal, flagging any that doesn't name a site.
  Offline, and read-only unless given `--apply`, which then scrubs every novel
  in that file so an independent scan can read the result. `--apply` refuses
  the live library. Point it at a library copy that still *has* the marks,
  since a scrubbed one has nothing left to catch.
- Site *moves* need the same treatment on a real library: `cargo run -p
  vesper-core --example live_migration -- <path-to-library.db> [--apply]`
  resolves each stale subscription on the new site and compares stored chapter
  text against the same numbers there, so a numbering mismatch surfaces before
  anything is written. Preview-only without `--apply`, and it refuses to apply
  when a sample disagrees. **Point it at a copy of a library, never the live
  one** — `%LOCALAPPDATA%/vesper/data/library.db`.

## Releasing

- **Versioning is minor-only:** 1.0.0 -> 1.1.0 -> 1.2.0. Never bump the patch
  component; it stays 0.
- The version lives once, in `[workspace.package]` in the root `Cargo.toml`
  (both crates inherit it). To release: bump it, run `cargo update -w` to
  refresh the lockfile, add a `CHANGELOG.md` entry, commit, then tag `vX.Y.0`
  and push the tag — `.github/workflows/release.yml` builds Windows/Linux/
  macOS binaries and attaches them to the GitHub release.
- Release notes are the `CHANGELOG.md` section under the `## X.Y.0` heading
  matching the tag (no `v` prefix, heading exact — the workflow extracts it
  verbatim). A tag without a matching entry fails the release job on purpose.

## Module map

Cargo workspace, two crates under `crates/`:

- `core` (lib `vesper-core`):
  - `fetch` — `Fetcher` trait; Tier-1 `ReqwestFetcher` (adaptive per-host
    backoff, jitter, bounded retries) and Tier-2 `CurlFetcher` (GET with full
    browser headers + `Referer`; form-encoded POST). Both return a typed
    `NotFound` on 404/410 (`is_not_found` is chain-aware) so sync can tell a
    permanent hole from a transient failure.
  - `source` — `Source` trait, declarative `SiteProfile`, `GenericSource`
    adapter, shared HTML extraction reused by hand-written adapters. Keep
    parsing synchronous so the non-`Send` `scraper::Html` never crosses an
    `.await`. `paragraph_texts` turns one `<p>` into stored paragraphs: a
    `<br>` is a line break inside the paragraph (the EPUB renders it as
    `<br/>`), a blank line from `<br><br>` starts a new paragraph, and a
    newline that is only HTML source formatting becomes a space, as a browser
    shows it. Taking `.text()` alone glued the words on either side of a
    `<br>` ("Chapter 001Good Morning Brother"). `strip_promo` keeps these line
    breaks when it cuts a mark.
  - `chikari` / `freewebnovel` / `lightnovelworld` / `royalroad` /
    `scribblehub` — hand-written adapters (site details above). `chikari` reads
    a JSON API rather than HTML, so it uses `serde_json` and no `scraper`.
  - `migrate` — one-shot library migrations, guarded by a `meta` key.
    Currently `migrate_lightnovelworld` (see the site-move invariant above).
    Generic over `Fetcher`, which is the seam the tests feed canned JSON
    through; `resolve_on_chikari` is public so `examples/live_migration` can
    preview a real library without writing to it.
  - `annotation` unwraps webnovel.com's annotation tags (see the invariant
    above). Pure, used at download and by `scrub`.
  - `promo` holds the site-advert matcher (see the invariant above).
    `strip_promo` is pure and works on one paragraph; `strip_promo_paragraphs`
    leaves a chapter that is nothing but marks alone. `fold` is public so the
    audit example groups removals the same way.
  - `refetch` — re-download stored chapters and replace their text (see the
    invariant above). Overwrite-only; there is no delete path by design.
  - `scrub` — strip injected site adverts and annotation tags from *stored*
    chapters, no network (see the invariants above). Uses `promo::strip_promo`, the
    same pure function the adapters apply at fetch time, and writes through
    `store::update_chapter_body` so the source attribution is left alone.
  - `repair` — re-fetch chapters stored as a site's gating placeholder (see the
    invariant above). `looks_like_gate_stub` and the replacement check are pure
    and unit-tested, including the short-author's-note case that length-based
    detection would eat; `repair_novel` drives them over a novel's sources.
  - `profiles` — built-in novgo profile plus user `.ini` files from
    `<config_dir>/profiles/` (bad files skipped with a warning).
    `crate::build_source` (lib.rs) resolves a URL to adapter + fetch tier.
  - `model` — domain types (`NovelMeta`, `ChapterRef`, `Chapter`,
    `NovelStatus`).
  - `epub` — EPUB packaging: reconstructed XHTML, atomic temp-file+rename,
    cover + `dc:subject` genre, "Missing Chapters" page for 404 gaps.
  - `paths` — library layout (`epub_path`, `novel_dir`). `relocate_epubs`
    moves a novel's EPUBs (single file and every volume) when `refresh` finds
    its title or author changed, never over an existing file, and removes the
    emptied folders. `refresh` moves rather than rebuilds first because a
    likely-complete novel may have had its chapters pruned, which makes the
    EPUB on disk the only full copy; it rebuilds only novels prune can't have
    touched.
  - `store` — SQLite persistence: novels/sources/chapters/chapter_gaps/meta
    schema, WAL, resume-aware insert, gap record/clear/list, normalized-title
    lookup, subscriptions listed in id order. `update_chapter_title` is the
    repair hatch for chapters stored while an adapter parsed titles wrong —
    inserts are `OR IGNORE`, so a re-sync alone can never fix them;
    `update_chapter_content` is the body equivalent, used by both the
    content-upgrade pass and `repair`. `repoint_source` (site moved) and
    `promote_source` (fallback takes over) both keep stored chapters
    attributed to a live source — see their invariants above.
    `update_chapter_body` is the no-network body edit (the advert scrub), which
    keeps `source_id` so the upgrade pass has nothing to redo.
    `find_novel_by_source_url` is how `fetch <url>` tells a subscription from a
    one-off. `chapters_shorter_than` narrows the placeholder scan. `meta` is the
    key/value table one-shot migrations mark themselves done in. `migrate()` is
    additive and idempotent; the one destructive step is the `novels` rebuild
    that adds `AUTOINCREMENT`, which runs with `foreign_keys=OFF` (`DROP
    TABLE` otherwise cascades every chapter away), refuses to drop the
    original unless the copied row count matches, and checks
    `foreign_key_check` before committing. rusqlite pinned to 0.31
    (cfg_select workaround). Connection is not `Send`, so the CLI uses a
    current-thread runtime.
  - `config` — flat self-generating `config.ini`; tolerant, escape-disabled
    reads so Windows `C:\` paths round-trip.
  - `sync` — `sync_novel`, the shared multi-source engine behind both `fetch`
    and `sync`. Backfilling walks the full ToC; a Live novel does a cheap delta
    check with full-walk fallback. Gap-fills from fallbacks, upgrades
    fallback-sourced chapters once the primary catches up, drives
    Backfilling->Live, returns a `SyncReport` (`.gaps` = unfilled only).
    Progress goes through a `SyncProgress` callback returning `ControlFlow`;
    `Break` stops cleanly after the current committed chapter and sets
    `SyncReport.interrupted` (how Ctrl+C becomes a resumable pause; an
    interrupted backfill does not transition to Live).
  - `update` — the self-updater (see the invariant above). The pure parts
    (version comparison, the release JSON, asset names, tarball extraction,
    the swap) are unit-tested. The network and swapping a running exe are only
    provable live: build a copy whose workspace version is one release behind
    and run `vesper update` from it.
  - `util` — filename sanitization, chapter number/title parsing, `now_unix`.
- `cli` (bin `vesper`): clap subcommands on a current-thread Tokio runtime.
  `fetch` takes an id, a title or a URL: a URL that no subscription holds
  downloads straight to an EPUB and stores **nothing** (no novel row, no
  chapters), which is the answer to "I just want this finished novel as a file".
  `write_epubs` is shared by that path and the library export, so volume
  splitting behaves the same in both.
  `sync` takes a single-instance advisory file lock (`fs2`) and appends to a
  log file. The in-place `n/m` progress line draws only when stderr is a
  terminal (`VESPER_FORCE_PROGRESS` forces it). `fetch` watches
  `tokio::signal::ctrl_c` and flips the flag that makes the progress callback
  return `Break`.
  - `cli::service` — `ServiceManager` trait, one impl per OS (`schtasks` /
    `systemctl --user` / `launchctl`). Generated unit/plist content is pure and
    unit-tested everywhere; only the scheduler glue is OS-gated. On Windows the
    task runs through a generated `wscript.exe` VBS wrapper so it's windowless;
    the VBS is removed on uninstall.
