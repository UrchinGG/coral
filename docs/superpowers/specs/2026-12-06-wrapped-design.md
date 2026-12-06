# /wrapped 2026 design

## Intent

A Spotify-Wrapped-style recap of a user's 2026 on Urchin, delivered as a `/wrapped` slash
command in coral-bot. It is for everyone who uses the bot (taggers, reviewers, people who only
do lookups), and it exists to be shared: each slide is an image built to be screenshotted or
copied. Success is people posting their cards in the Urchin Discord and elsewhere, which also
advertises the server through the watermark.

## Goals

- A private, paginated deck of image slides about the user's 2026 activity.
- A summary card the user copies and posts themselves.
- Numbers that are honest about what the data covers, and agree with `/leaderboard` yearly.
- Safe to ship on the production bot behind a staff-only gate for testing.

## Non-goals

- No public posting by the bot. The bot never sends a Wrapped message visible to others.
- No game stats other than Bedwars.
- No new background jobs or tables for this feature.
- Not a permanent command: it exists for the 2026 season only.

## Anti-goals

- Numbers that contradict `/dashboard` or `/leaderboard` without explanation.
- Exposing alt accounts or hidden-username tags to anyone the user did not choose to show.
- A slide full of zeros. Empty slides are skipped.
- Database load spikes when it opens to everyone.

## Constraints and data facts

- Stack: Rust, serenity (`next`), sqlx raw SQL, Components V2, custom raster renderer in
  `crates/render` (Minecraft font via `mctext`), PNGs sent as attachments.
- Coral replaced the previous bot (MongoDB `urchindb`, "urchinv1") around mid-2026. The
  importer in `crates/migration` brought over only:
  - members, with `join_date` and a lifetime `request_count` (no dates);
  - tags that were still active at the switch, with `author` and `added_on`.
- Since the switch, all of these are kept with timestamps:
  - `player_events`: append-only tag log (set, clear, overwrite);
  - `review`, `review_vote`, `review_evidence`, `review_revision`;
  - `api_caller_hour`: hourly requests, kept 400 days, so all of 2026 since the switch is
    covered;
  - `player_snapshots`: full Hypixel player JSON as deltas, only when someone looked the
    player up.
- Pre-switch snapshots exist with `source = 'migration'`; the owner believes these hold only
  Bedwars. Bedwars is therefore the only game shown.
- Lifetime-only counters on `members` (`accepted_tags`, `rejected_tags`, `accurate_verdicts`,
  `incorrect_verdicts`) have no per-year form. 2026 values are recomputed from votes and
  review outcomes, mirroring `commands/blacklist/review/resolve.rs:169-216`; admin
  corrections mean they can differ slightly from `/dashboard`.
- `vote_granted` / `tag_granted` are booleans with no date, and the v1 import set both for
  grandfathered members (`crates/migration/src/sink.rs:165`). The flags therefore say
  nothing about when standing was earned and are not used by Wrapped.
- Scale (prod, 2026-12-06): 9,600 registered members, 31k active tags, 65M player snapshots
  (207 GB). Per-user snapshot reads must use the `(uuid, timestamp)` index; never scan.

## Approaches considered

1. **All on demand.** Every run computes the user's stats and the global distributions for
   percentiles, cached 1 hour per user. Simplest, but ranking queries over the full tables
   run once per user per hour, which risks load spikes when it opens to everyone.
2. **Nightly precompute.** A job writes every member's Wrapped into a `wrapped_2026` table.
   Fast reads and cheap percentiles, but needs a migration and a job, is stale for up to a
   day (conflicts with the chosen 1-hour freshness), and computes data for thousands of
   users who never open it.
3. **Hybrid (chosen).** Personal stats computed on demand and cached 1 hour per user; shared
   numbers (community totals, top 3s, each board's full ranking) computed once an hour for
   everyone and cached, so a user's rank is a lookup. Slides render lazily on first view and
   the PNGs are cached. No migration, matches the 1-hour freshness, keeps heavy queries to
   one run per hour, and reuses the leaderboard ranking SQL so ranks match `/leaderboard`.

The owner picked the hybrid.

## Decisions made with the owner

### Access

- Must be a member of the home guild (`HOME_GUILD_ID`). Non-members get an ephemeral reply
  pointing to discord.gg/urchin.
- Testing phase: Helper+ (`AccessRank::Helper` or higher) only. The gate is lifted later to
  every member of the home guild.
- Available Dec 1, 2026 to Jan 7, 2027. Outside the window, an ephemeral "Wrapped is not
  available right now" reply.
- Users see only their own Wrapped. Moderator+ can pass `user:` to view another user's
  (to check or debug). Viewing someone else's is still ephemeral.

### Year boundary

- 2026 means `[Jan 1 2026 09:30 Eastern, Jan 1 2027 09:30 Eastern)`, the same boundary as
  `Period::Yearly` in `crates/database/src/periods.rs`.
- Between Jan 1 and Jan 7 2027 the window must stay fixed on 2026, so queries need an
  upper bound as well as `since`.

### Delivery

- Every response is ephemeral.
- The deck shows one image slide at a time with Back / Next buttons and a page indicator.
- A Summary button shows the summary card with the line: "Right-click (desktop) or
  long-press (mobile) the image, then Copy Image." There is no public share.
- Every image carries a `discord.gg/urchin` watermark.

### Look and tone

- Wrapped-style pacing (one headline number per slide, generous space) on the dark visual
  language of the existing Bedwars and Duels stats cards, using the same renderer and font.
- Copy is clean and factual, not jokey.

### Empty data

Slides with no data are skipped. Everyone still gets Intro, Community and Summary.

### Pre-switch data

- Tag slides count all of 2026, imported v1 tags included.
- Review, vote and lookup slides carry a "since <switch month>" note.

### Slides, in order

1. **Intro.** Username, 3D skin render of the selected linked account (if any), "Your 2026
   on Urchin".
2. **Tagging.** Contents:
   - tags placed in 2026, broken down by type in tag colours;
   - favourite type;
   - how many are still active;
   - biggest catch: the highest current Bedwars star among players they tagged in 2026
     where the tag is still active (end state from `tag_ends_sql`), the type is one of
     `sniper`, `blatant_cheater`, `closet_cheater`, `confirmed_cheater`, and
     `hide_username` is false. Star comes from the latest stored snapshot;
   - time patterns: busiest month and favourite weekday.
3. **Reviews.** Contents:
   - reviews submitted, accepted and acceptance rate;
   - votes cast and 2026 vote accuracy (recomputed);
   - evidence added;
   - a "since <switch month>" note.
4. **Lookups.** API requests made in 2026, busiest month, day of the week and hour, from
   `api_caller_hour`; "since <switch month>" note.
5. **Bedwars.** Gains over the year for one linked account:
   - stars, wins, final kills, and FKDR before and after;
   - a dropdown lets the user pick which linked account to show; the default is their
     primary account;
   - baseline: the last snapshot before the 2026 start if one exists, otherwise the
     earliest 2026 snapshot;
   - when the baseline-to-now window is under 6 months, a note says the numbers cover
     only since <date> and may understate the year;
   - skipped if the account has no usable baseline.
6. **Rankings.** Exact rank plus percentile on every board the user appears on, e.g.
   "#12 of 840 taggers (top 2%)". Boards use the yearly `/leaderboard` definitions.
   `CorrectVotes` has no time window on the leaderboard, so it uses the recomputed 2026
   correct-vote count instead.
7. **Milestones.** Any of:
   - reached Reviewer: shown only if the review that brought them to the `review_rules`
     accepted-submission threshold (5 by default) resolved in 2026, dated by its
     `resolved_at`;
   - reached Trusted: shown only if the vote that brought them to the correct-vote threshold
     (25 by default, using the same correct-vote rule as `standing.rs`) landed in 2026,
     dated by that review's `resolved_at`. The ratio rule is ignored for this milestone;
   - both are rebuilt from history and ignore `vote_granted` / `tag_granted`, so
     grandfathered v1 members simply do not get them;
   - a 100th, 500th or 1000th tag ever reached during 2026; this undercounts users whose
     v1 tags were removed before the switch;
   - years as a member, from `join_date`;
   - firsts: their first tag, review and vote of 2026, with dates.
8. **Community: "Urchin in 2026".** Contents:
   - totals: tags placed, reviews resolved, votes cast, requests served;
   - top 3 taggers and top 3 reviewers;
   - tag-type breakdown in tag colours.
9. **Summary.** The copyable card. Contents:
   - skin, username and persona title;
   - the headline numbers (tags, reviews, lookups);
   - best rank;
   - biggest catch;
   - Bedwars line;
   - watermark.

### Personas

Each user gets exactly one: the first match in the table order below.

- Time-based titles use only tags placed, votes cast and evidence added (not API lookups),
  and need at least 20 such actions in 2026.
- Night Shift and Weekend Warrior use Eastern time.

| Title | Rule |
|---|---|
| Night Shift | over 50% of qualifying actions between 00:00 and 06:00 |
| Weekend Warrior | over 50% of qualifying actions on Saturday or Sunday |
| The <Type> Specialist | over 60% of their 2026 tags are one type |
| The All-Rounder | meaningful activity in at least three areas |
| The Reviewer | votes outnumber tags |
| The Investigator | added evidence to many reviews |
| The Tagger | tagging dominates |
| The Scout | many lookups, few tags or votes |
| The Observer | everything else (low activity) |

### Freshness

- Per-user stats are cached for 1 hour.
- Shared numbers (community totals, top 3s, rankings) are recomputed hourly.
- Rendered slide PNGs are cached alongside the user's stats.

## Proposed structure (builder may adjust)

- `crates/database/src/wrapped.rs`: `WrappedRepository` with the per-user queries and the
  shared aggregate queries, all taking `[start, end)` bounds. Extend `LeaderboardRepository`
  (or its ranking SQL) with an optional upper bound rather than duplicating it.
- `crates/coral-bot/src/commands/user/wrapped/`, split by responsibility:
  - `mod.rs`: register, run and component dispatch;
  - `stats.rs`: assembling the per-user stats struct and choosing the persona;
  - `cache.rs`: the per-user and shared caches;
  - `cards/`: one renderer per slide plus the summary card.
- Register the cards in the offline preview binary (`crates/coral-bot/src/bin/preview.rs`) so
  every slide can be rendered from fixture data without Discord.
- Pack the view state into the button custom id, as in `/leaderboard`: target user, slide
  index and selected account.

## Left to the builder

- Exact SQL. Tag counts must follow the same overwrite and same-author-replacement rules as
  `tag_ends_sql` and the taggers board.
- Exact layout, colours and sizes of each card, within the look above. Get the owner's eyes
  on preview renders early.
- Cache storage: in-memory like `leaderboard_cache`, or Redis. Either is acceptable.
- Thresholds for "many" and "low" in the persona rules, chosen from the real distribution.
- Wording of each slide, in the clean factual tone.

## Repo conventions

- No code comments in this feature.
- No emojis in code. Discord custom emotes from the tag definitions are fine.

## Revisions after the first previews (2026-12-06)

The owner reviewed the rendered slides and asked for more on each one. These override the
sections above where they differ.

- **Backgrounds and accents.** Each slide has its own blurred Minecraft screenshot, shaded dark,
  a coloured accent bar along the top in the slide's colour, and a faint Urchin logo.
- **Animation.** Slides that show numbers are GIFs that play once in about one second: numbers
  count up, bars and the heatmap grow in, and the last frame holds. Intro and Summary stay PNGs
  so Copy Image works everywhere.
- **Bedwars.** Uses the real prestige star from `/bedwars` and nine stats: games, wins, final
  kills, beds broken and kills gained, plus WLR, FKDR, BBLR and KDR from before to after.
- **Tagging.** Adds a line comparing the user's pace and share with everyone's tags, a tag-type
  breakdown with icons, a year heatmap, longest streak, busiest day and a "best month" callout
  (tags plus votes).
- **New Catches slide.** The top 5 catches with heads and prestige stars, and the user's 3 most
  checked tags.
- **Most checked tags.** Per-player lookups are only kept 14 days. For 2026 the count is
  estimated from how many stat snapshots each tagged player got in the year, labelled as
  "checks". This is a new table and background pass, which overrides the "no new tables or jobs"
  non-goal at the owner's request:
  - `api_player_day` stores lookups per player per day;
  - the admin rollup job fills it one complete day at a time, starting from the oldest kept log;
  - it is kept 400 days.
  Once its coverage starts before a year's window, Wrapped uses the exact counts instead.
- **Rankings.** Each row gets a bar that fills to the user's percentile.
- **Reviews and Lookups.** Each gets a line comparing the user with all of 2026. Reviews also
  gets a votes-by-month chart.
- **Intro and Summary.** Larger skin, a persona badge and a one-line reason for the persona.
- **Hidden-username tags count.** The owner decided that catches and most-checked tags include
  tags placed with `hide_username`. That flag hides who placed the tag, and the deck is the
  author's own. This overrides the `hide_username` rule under "Biggest catch".
- **Bedwars needs data from the year.** The slide is skipped when no snapshot of the account
  falls inside the window, or when nothing changed. When the latest snapshot is more than 30
  days before the window's end, the slide says the numbers run only through that date.
