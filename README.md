# Vesper

Vesper downloads webnovels and turns them into EPUBs. You give it a novel's
URL, it tracks the story, fetches chapters at a polite pace, and keeps an
EPUB in your library up to date — on demand, or on a schedule in the
background if you set it up that way.

It currently understands novgo.net, chikari.moe, freewebnovel.com,
royalroad.com and scribblehub.com. A nice side effect of supporting several
sites: if a novel exists on more than one of them, you can attach the extra
sites as fallbacks. Chapters that are missing or dead on the main site get
quietly filled in from the others, and you still end up with one EPUB, not
three copies of the same book.

Everything you download is cached in a local SQLite database. Exporting,
re-exporting, splitting into volumes — none of that ever hits the network
again.

## Quick start

```
vesper subscribe https://www.royalroad.com/fiction/12345/some-novel
vesper fetch "Some Novel"
vesper export "Some Novel"
```

That's the whole loop. You'll find the result at
`Documents\lightnovels\<Author>\Some Novel\Some Novel.epub`.

If you'd rather not do this by hand every time a chapter drops, turn on
`auto_export` (and `auto_append`) in the config, then:

```
vesper service install
```

This registers a per-user scheduled task — Task Scheduler on Windows, a
systemd user timer on Linux, launchd on macOS — that runs `vesper sync`
every hour by default. There's no daemon sitting in the background eating
memory; between runs, nothing is running at all. On Windows the task is
windowless, so you won't get a console flashing at you every hour.

## Commands

A note before the list: wherever a command takes `<novel>`, you can pass
either the numeric id or the title. `vesper subs` shows both.

### subscribe

```
vesper subscribe <url> [--force]
vesper sub <url>
```

Start following a novel, with the page you gave as its main source. This
registers the novel and grabs its metadata (title, author, cover, status) —
it doesn't download any chapters yet; that's what `fetch` is for.

One thing to know: if the title matches a novel you already follow, Vesper
refuses and tells you to use `add-source` instead. The comparison is
deliberately loose — case, spacing and punctuation are ignored — because two
sites will happily format the same title three different ways, and the
whole point is to avoid ending up with duplicate novels. If it's genuinely
a different story that happens to share a name, `--force` gets you past the
check.

### add-source

```
vesper add-source <novel> <url>
```

Attach another site's copy of the novel as a fallback. Fallbacks are ranked
below the main source: they're only used to fill chapters the main site
doesn't have, and if the main site later provides a chapter that a fallback
filled in earlier, the main site's version wins. You'll get a warning if the
titles don't match, but the source is still added.

If the novel had permanently missing chapters (see `subs --gaps` below),
adding a source re-opens the backfill so the new site gets a chance to
provide them.

### set-primary

```
vesper set-primary <novel> <source>
```

Promote one of a novel's sources to be the main one, demoting the current
main source to a fallback. This is what you want when a site shuts down and
the novel has somewhere else to go.

Name the source however it appears in `vesper subs` — either its site name
(`freewebnovel`) or its URL. If you have the same site attached twice, the
name is ambiguous and you'll be asked for the URL instead.

Chapters you already downloaded are kept and re-attributed to the new main
source, so nothing is re-fetched. Vesper never reorders sources on its own
when a site starts failing. A site that's down for an hour looks exactly like
one that's gone for good, and switching the main source over and back would
cost a full download of the novel each way. You decide when a site is gone.

### subs

```
vesper subs [--gaps]
```

List everything you follow: each novel, its main source, its fallbacks, and
any chapters that are permanently missing. "Permanently missing" means the
main site returns a hard 404 for that chapter number and no fallback has it
either — some sites have holes in their chapter numbering where chapters were
deleted or merged, and there's simply nothing there to download. (chikari is
the exception: it publishes its real chapter list, so Vesper never asks it for
a chapter that isn't there.) `--gaps` filters the list down to novels
that have such holes, which is handy for deciding where an extra source
would actually help.

### fetch

```
vesper fetch <novel|url> [--limit N] [--out PATH]
```

Download missing chapters into the database. It always resumes from
wherever it left off, so interrupting it costs you nothing. `--limit`
caps how many chapters this run downloads (`--limit 0` means everything
that's missing, which is also the default behavior).

You can also give it a URL. If you already follow that novel, it fetches as
usual. If you don't, Vesper downloads the chapters, writes the EPUB and stores
nothing: no subscription, no chapters in the database. That's the short way to
grab a finished novel you have no reason to keep following, instead of
subscribing, fetching and unsubscribing to get one file. `--out` puts the book
where you want it; without it, it lands in the usual library folder, split into
volumes if you have that configured. Nothing is stored, so there's nothing to
resume: Ctrl+C part-way writes the chapters it already has and says how far it
got.

Ctrl+C is handled gracefully: the chapter currently downloading is finished
and saved, then the command stops and tells you how to resume. If you press
Ctrl+C a second time it aborts immediately instead. Progress is shown as a
single updating `n/m` counter — only when you're actually at a terminal;
redirected output stays clean. If you want the counter anyway, set the
`VESPER_FORCE_PROGRESS` environment variable.

### export

```
vesper export <novel> [--out PATH]
```

Build the EPUB from cached chapters, cover image and genre included. The
write is atomic — the file is assembled elsewhere and swapped in — so a
crash mid-export can't leave you with a corrupt half-book. If the target
file is locked because something else has it open (Calibre, an e-reader
still plugged in, OneDrive doing its thing), the export is marked pending
and retried on the next sync.

If the novel has permanently missing chapters, the EPUB opens with a page
listing them, so future-you knows the gap was the site's fault and not a
broken download.

### sync

```
vesper sync [--limit N]
```

Update every subscription in one pass: check for new chapters, download
them, fill gaps from fallbacks, and run whatever automatic exports are due.
This is exactly what the scheduled task runs, but you can invoke it by hand
whenever. It takes a lock so overlapping runs skip instead of stepping on
each other — running it manually while the scheduled one is going is
harmless.

Novels that are fully caught up get a cheap freshness check rather than a
full crawl, so a sync where nothing changed is fast and light on the sites.
It only prints the novels that had something happen (new chapters, chapters
no source has, a failure) and then a one-line summary, so a quiet run is a
single line. The log records every novel either way.

### refresh

```
vesper refresh <novel|all> [--titles]
```

Re-fetch a novel's metadata (title, author, cover, genre, status) from its
primary source, leaving chapters alone. Useful when the author field was empty
at subscribe time (some sites are slow to fill these in), a site renamed the
novel or fixed a typo in its title, or a novel finally flipped to "Completed".
`all` does every subscription.

The EPUB lives in a folder named after the author and title, so when either
changes, Vesper moves the existing EPUB to the new folder and removes the old
one if it ends up empty. It then rebuilds the book so the title inside matches,
except for a likely-complete novel, whose chapters `prune` may already have
deleted: that one is only moved, and its inside title catches up the next time
it is exported. A file already sitting at the new path is never overwritten.

`--titles` additionally re-reads the *chapter* titles of everything already
downloaded and overwrites the ones that differ. A normal sync never revisits a
chapter it already has, so this is the way to repair titles that were saved
while a site's parsing was wrong. It costs one request per stored chapter, so
it's slow on a long novel — expect it to take a while and be gentle with it.
When `auto_append` is on, the EPUB is rebuilt for you as soon as the text
changes. Otherwise Vesper prints the export command to run.

### refetch

```
vesper refetch <novel|all> [--chapters 152-154] [--dry-run]
```

Re-download chapters you already have and replace their text. Normal syncing
never revisits a chapter it has, so this is the way to pick up a change the
site made after you downloaded it — a run of chapters that were accidentally
duplicates and have since been corrected, or a chapter that was updated with
text it was missing.

`--chapters` takes a single number, a range, or a list: `152`, `152-154`,
`1,5,10-20`. Ranges include both ends. Without it, the whole novel is
re-downloaded, which on a long novel is a lot of requests — `--dry-run` first
if you want to see what would change.

`all` does every subscription, one request per stored chapter, so it is a long
job on a real library. It isn't combined with `--chapters`: chapter 152 is a
different chapter in every novel. A novel whose site can't be reached is
reported and skipped rather than stopping the rest.

Chapters whose text already matches the site are left alone rather than
rewritten, so a refetch that finds nothing new costs you nothing but the
requests.

Refetch only ever overwrites. It has no way to delete a chapter, so a run that
goes wrong costs you nothing but the requests. If a site drops a chapter after
you downloaded it, your copy stays.

When `auto_append` is on, the EPUB is rebuilt for you as soon as the text
changes. Otherwise Vesper prints the export command to run.

### repair

```
vesper repair <novel|all> [--chapter N] [--dry-run]
```

Re-download chapters that were saved as a site's "log in to keep reading"
placeholder instead of the actual chapter. Sites that gate part of their
catalogue serve those with an ordinary success response, so the download looks
like it worked and the placeholder ends up stored as the chapter's text. A
normal sync will never fix it — it doesn't revisit chapters you already have.

Vesper finds them by their wording, not by how short they are, so a genuinely
brief chapter (an author's note between arcs, say) is left alone. Use
`--chapter N` to force a single chapter that this doesn't recognise, and
`--dry-run` to see what it would touch first.

A replacement is rejected if it's a placeholder itself, or if it isn't longer
than what you already have, so running this against a site that's down — or one
that's still gating the same chapters — can't damage good chapters.

When `auto_append` is on, the EPUB is rebuilt for you as soon as the text
changes. Otherwise Vesper prints the export command to run.

Fallbacks are used. Repair tries each of a novel's sources in turn, so if the
main site is still gating a chapter but a fallback carries it in full, the
fallback is what you get. That's a good reason to attach one
(`vesper add-source`) before repairing a novel whose main site gates chapters.

### scrub

```
vesper scrub <novel|all> [--dry-run]
```

Take out the adverts some sites inject into chapter text: short lines like
"Enjoy more content from freewebnovel", either sitting there as their own
paragraph or tacked onto the end of a real one. New downloads are cleaned as
they arrive, so this is for chapters you saved before that existed. It reads and
rewrites the database only, so it costs no requests and takes seconds.

What makes it safe is that the advert ends on the site's name. A novel about an
in-story empire is untouched, because prose says "the Empire" and carries on
past it, while the advert stops there. `--dry-run` counts them first so you can
see what it would touch.

It also unwraps the annotation tags some freewebnovel and chikari.moe chapters
carry, copied from webnovel.com's paragraph comments: an `<anno ...>` tag around
a passage with a stray comment count after it, and the author's hidden note for
that passage. The passage is kept as it was, and the note becomes the chapter's
last paragraph, starting with "Note:".

Chapters it changes are marked for re-export, so run `vesper export <novel>`
afterwards, or let `auto_append` handle it.

### unsubscribe

```
vesper unsubscribe <novel>
vesper unsub <novel>
```

Stop following a novel. This also deletes its cached chapters, so if you
think you might come back to it, export first. Already-exported EPUBs are
never touched.

### prune

```
vesper prune [--retention-days N]
```

Reclaim disk space by deleting cached chapters — but only for novels that
are actually done: labeled complete by the site, no new chapters observed
for a good while, and already exported. The paranoia is intentional; site
status labels lie all the time ("completed" novels come back from the dead
constantly), so the label alone is never enough. Chapters that haven't been
exported yet are never deleted, period. Vesper remembers what it pruned, so
checking a finished novel for updates doesn't download it all over again. If a
pruned novel does revive, the next sync downloads the pruned chapters back
along with the new ones and rebuilds the EPUB once it has them all; until
then the existing EPUB is left alone. `vesper fetch <novel>` brings them back
on request, and `vesper subs` shows how many a novel has pruned.

### service

```
vesper service install [--interval-minutes N]
vesper service uninstall
vesper service status
```

Manage the background sync job. Per-user, no admin rights needed, on all
three platforms. The interval defaults to whatever `poll_interval_minutes`
says in the config; note that it's baked in at install time, so if you
change the config value later, run `install` again to apply it.

On Windows, a copy of `vesper.exe` downloaded with a browser is marked as
coming from the internet, and SmartScreen stops the scheduled task from
starting it until the mark is cleared. `install` and `status` tell you when
that's the case. To clear it, open the file's Properties and tick Unblock, or
run `Unblock-File` on it in PowerShell. You only need to do this once:
versions installed by `vesper update` don't carry the mark.

### update

```
vesper update
```

Download the latest release from GitHub and put it in place of the copy you
ran. The background sync runs that same file, so it picks up the new version
too, without reinstalling the service. Before replacing anything, Vesper runs
the download and checks that it reports the version it should, and it never
installs a version older than the one you have. If a sync is running, it
stops without changing anything; run it again once the sync is done.

On Windows a running program can't be deleted, so the old copy is renamed to
`vesper.exe.old`, starts the new version in the background and exits, and the
new version deletes the old file as soon as it's free. If something else still
has the old file open, such as another Vesper command that was already
running, it's removed the next time Vesper runs instead.

### status, config, profiles, list

```
vesper status
vesper config
vesper profiles
vesper list <url>
```

The look-don't-touch commands. `status` shows where the database and log
live, how many novels you follow and in what state, the novels that need
attention (chapters no source has, an EPUB that couldn't be written), when
the last sync finished, any errors from the most recent one, and whether a
newer version of Vesper is out. It's the
first place to look when something seems off; `subs` has the full list. `config` prints the
config file's path and current values. `profiles` lists the site profiles
Vesper knows about and where to put your own. `list` is a dry run: it walks
a novel's table of contents on the site and reports the chapter count and
the first/last entries, without saving anything — good for checking whether
Vesper can handle a page before you commit to subscribing.

## Configuration

Vesper writes a `config.ini` with commented defaults the first time it
runs; `vesper config` tells you where it landed. It's a flat file, no
sections to worry about. Here's each option, with defaults:

- `output_dir` (default `Documents/lightnovels`) — the root of your
  library. Books are laid out as `<output_dir>/<author>/<novel>/`, with the
  EPUB(s) inside.

- `request_delay_ms` (default `1500`) — how long to wait between requests
  to the same site, in milliseconds, with a bit of random jitter on top.
  Please use this one responsibly. If you don't care about the sites
  themselves, you should at least care about the fact that you'll most
  likely get your IP temporarily banned if you go overboard — these sites
  sit behind Cloudflare and they do notice. The default is deliberately
  conservative; a long backfill overnight beats a fast one that gets you
  blocked halfway through. Vesper also backs off on its own when a site
  starts returning 429s, but don't make it come to that.

- `poll_interval_minutes` (default `60`) — how often the background sync
  runs. Read at `service install` time, so changing it later means
  reinstalling the service. Hourly is plenty for novels that update once a
  day; there's little to gain from hammering a site every five minutes.

- `auto_export` (default `false`) — export the EPUB automatically once a
  novel's initial backfill finishes. Off by default so your first
  experience isn't Vesper silently writing files while you're still
  figuring out the tool, but for the hands-off workflow you want this on.

- `auto_append` (default `false`) — once a novel is caught up, re-export
  automatically whenever new chapters arrive. The companion to
  `auto_export`: that one handles the initial export, this one keeps the
  file current afterwards. With both on and the service installed, you
  never have to think about a novel again after subscribing.

- `split_every_chapters` (default `0`) — split exports into volumes of N
  chapters each, named `<novel> - Vol 01.epub` and so on. `0` means one
  single file. Mostly useful for the thousand-chapter monsters that some
  e-readers choke on as a single EPUB.

- `retention_days` (default `30`) — how long to keep a finished novel's
  cached chapters around after export before `prune` may delete them. This
  only bounds `prune`; nothing is deleted automatically.

- `quiet_grace_days` (default `30`) — how long a "completed" novel has to
  stay quiet — no new chapters — before Vesper actually believes the label.
  This is the safeguard behind `prune`: plenty of novels are marked
  complete and then get a sequel, a bonus arc, or just come back. Thirty
  days of silence on top of the label is when Vesper starts trusting it.

- `likely_complete_recheck_days` (default `7`) — once a novel is judged
  genuinely complete, how often to still check on it. Instead of polling
  it every sync like an active novel, Vesper looks in once a week — often
  enough to catch a revival, cheap enough not to matter.

- `log_path` (default `vesper.log` in the app-data directory) — where the
  background sync writes its log, since it has no console to print to.

- `check_for_updates` (default `true`): once a day, sync asks GitHub which
  version of Vesper is the latest, and `vesper status` tells you when it's
  newer than yours. Nothing is downloaded or installed until you run
  `vesper update`. Set it to `false` and Vesper never asks.

## Where things live

- Your EPUBs: under `output_dir`, as described above. Filenames are
  sanitized automatically, so novels with `:` or `?` in the title won't
  blow up on Windows.
- The database (and the sync lock file): the local app-data directory —
  `%LOCALAPPDATA%\vesper\data\` on Windows, the XDG/Library equivalent
  elsewhere. Deliberately *local* app data, so the database doesn't get
  dragged through roaming profiles.
- Config and custom site profiles: the user config directory. Don't
  memorize any of these paths — `vesper status`, `vesper config` and
  `vesper profiles` print the real ones on your machine.

## Adding a site

If the site is plain server-rendered HTML, where the chapter list is real
markup with `?page=N` page links, you don't need to touch the code. Drop an
`.ini` profile describing the site into the profiles folder (`vesper profiles`
prints where that is) and Vesper picks it up on the next run. The smallest
profile looks like this:

```
[profile]
name = mysite
host = mysite.com
content_selector = #chapter-content
```

`content_selector` is the CSS selector for the element holding the chapter
text. The novel's title, author, genre and status are read from the page's
`og:novel:*` meta tags and the cover from `og:image`; a page without
`og:novel:novel_name` falls back to `og:title` or `<title>` for the title. The
folder has a generated README.txt covering the optional keys, such as how
chapter links are recognised and which query parameter paginates the chapter
list. novgo.net ships as a built-in profile you can crib from; `vesper profiles`
lists it.

Sites that render their chapter list with JavaScript or need special
request handling are hand-written adapters in the source; chikari,
freewebnovel, royalroad and scribblehub cover a decent spread of examples if
you want to write one.

## Building

```
cargo build --release
```

The binary lands at `target/release/vesper.exe` (or without `.exe`,
elsewhere). `cargo test` runs the test suite. If you're curious why things
are built the way they are, `DESIGN.md` goes into the reasoning.
