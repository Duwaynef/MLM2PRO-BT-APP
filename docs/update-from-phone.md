# Update from the Phone

The Settings page of the Phone & Tablet Page can ask the computer to update
itself, so you do not have to walk back to it.

The computer also checks for a new version by itself each time the app starts.
That is the **Check for updates automatically** switch (on by default) in
**Settings** -> **General** -> **Updates**. The manual check still works when
it is off.

## Using it

1. Open the page on your phone or tablet (Settings → Phone & Tablet gives
   the code and the address; the page is HTTPS).
2. Open **Settings → App update**. It shows the version running now.
3. **Check for updates** asks the computer to look; when something is newer,
   its version and the release notes appear, as plain text. What counts as
   newer is the **Update channel** row of the page's settings
   (Settings → General → **Updates** card → Update channel): **Preview** offers preview and
   test builds as well, **Stable** offers full releases only. Until a pick is
   made the channel follows the build — a preview build offers previews, a
   full release only full releases — and the row shows the channel in force.
   When the stable channel has no full release yet, the card says **No stable
   release yet**; it never claims the app is up to date when the channel is
   simply empty.
4. **Update and restart** asks first, naming the version, and says the app
   closes, installs and restarts — and that any text you are typing on the
   computer is discarded. The computer then works while your phone watches a
   full-screen progress (downloading with a percentage, verifying, installing,
   restarting), reconnects every two seconds, and ends with one of:
   - **Updated to X.** — it came back on the version you asked for;
   - **The update did not finish: still on Y.** with the reason — it came back
     on the old version;
   - **The app has not come back. Check the computer.** — three minutes with
     no connection.

Over plain HTTP the card shows only a hint: updating needs HTTPS, the same
rule as the password and the other secure settings.

## After it

The page keeps running for **one run** after such an update, on the same port
and connection, even though the saved setting is off — a marker the update
leaves behind is deleted the moment the next run reads it, so it can never
come back on its own. The desktop's Phone & Tablet Page section says
"On for this run, after an update from the phone" with a **Turn Off** button;
your own Web settings always win, and nothing is written to them.

## What is refused, and why

- An update already running — one at a time.
- The update available changed since the page loaded — the phone always
  installs the version it showed you, never a newer one it never showed you.
- No update available right now.
- This installation cannot replace itself — an old preview build, or a release
  without the archive for this computer. **Updating from preview 8 cannot be
  done from the phone**; from preview 9 on it can. On those builds, download
  the new version on the computer instead.
- A shot video still downloading, or a putt being tracked — the restart waits
  for them instead of cutting them off.

The installer downloads over HTTPS only and checks the archive's SHA-256
against the release's checksums before anything is replaced.

## For the maintainers

The marker file, the refusal list, the test coverage, the Windows/macOS
restart review and what only a real machine can prove live in
`docs/TEST_PLAN.md` and in `src/update_marker.rs`; the code itself is in
`src/updates.rs`, `src/backend.rs` and `src/web/`.
