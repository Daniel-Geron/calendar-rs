# calendar-rs

**A fast, tiny, native Windows client for Google Calendar and Google Tasks, written in Rust.**

No Electron, no browser engine, no GPU driver: one ~15 MB `gcal.exe` that opens instantly and idles at about **30 MB of RAM**, a small fraction of what a browser tab with the calendar uses.

<p align="center">
  <img src="docs/screenshots/week-light.png" alt="Week view in the light theme" width="49%">
  <img src="docs/screenshots/week-dark.png" alt="Week view in the dark theme" width="49%">
</p>

- 📅 Day, week, month, year, schedule and custom views, with drag-and-drop to create, move and resize events, and undo for all of it
- ✅ Google Tasks in the calendar, with times, repeats and reminders, and any event can be turned into a task
- 🔔 Windows notifications with Snooze and Join, even when the app is closed (the 3 MB background helper), when events start and when they end
- 📌 **Today widget**: today's events in a small window, anywhere on your desktop, pinned on top if you like
- 🗓️ **Plan my days**: list what you like to do and every day gets a different mix, fitted around your events
- ↔️ Real right-to-left support for Hebrew and Arabic, including mixed lines
- ⌨️ The Google Calendar keyboard shortcuts you already know
- 🔒 Your data goes only between your PC and Google, through your own OAuth client

**[⬇ Download the latest release](https://github.com/Daniel-Geron/calendar-rs/releases/latest)**: one `gcal.exe`, no installer. You'll need your own free Google OAuth client; see [Setup](#setup-one-time).

> *Screenshots are from `gcal.exe --demo`, which uses made-up events and needs no Google account.*

## Memory use

| | Working set | Private |
|---|---|---|
| calendar-rs (release, week view) | ~30 MB | ~15 MB |
| Same UI rendered with OpenGL (eframe/glow) | ~100 MB | ~140 MB |
| calendar.google.com in a browser tab | several hundred MB | |

*Measured on Windows 11 with an NVIDIA GPU. Most of the OpenGL figure is the graphics driver's DLLs.*

## Screenshots

| Event details | Month view |
|---|---|
| ![Event popup with Google Meet link and guests](docs/screenshots/popup.png) | ![Month view](docs/screenshots/month.png) |

**Plan my days** builds a schedule around your existing events:

![Day planner](docs/screenshots/planner.png)

## Features

### Views

- **Day, Week, Month, Year and Schedule**, a **custom view** (2 to 7 days, or 2 to 4 weeks), a small month in the sidebar, week numbers if you like them, and weekends you can hide
- Overlapping events share the width, all-day and multi-day events get bars, and a red line shows the time right now
- When a day has more than fits, **"N more"** opens a small list of that day, and the arrow above the hours shows every all-day event
- Previous and next: `J`/`K`, the mouse's **back and forward buttons**, or a **sideways swipe** on a touchpad. In the month view, scrolling changes the month.
- **Zoom the hours** with `Ctrl` + scroll in the day and week views
- The **Schedule** goes on for as long as you like ("Show later events"). The **Year** view shades each day by how many events it has.
- Point at an event whose name is cut off to see its full title, time and place
- The small month has a dot under days with events. In the year view, click a month's name to open it.
- **Hebrew dates** next to the usual ones (Settings → Alternate calendar), in Hebrew letters or with English month names
- **World clock** in the sidebar and a **secondary time zone** as a second column of hours. Type a city to find its time zone.

### Creating and changing events

- **Click or drag on empty space** (the hours, the row of all-day events, or days in the month view) to add an event right there: a block appears with a small card for its title, day, times and calendar. `Enter` saves, **More options** opens the full editor. Drag the block or its edges to change its time before saving.
- **Drag an event** to move it, or drag its top or bottom edge to stretch it. Drop it on the all-day row to make it an all-day event, or drag one down into the hours to give it a time. Times snap to 15 minutes, the hours scroll when you get near their edge, and `Esc` cancels.
- **Type times and days** the way you like: `9`, `9:05`, `930`, `9pm`; `25/12`, `monday`, `+3 weeks`
- **Undo** anything you change: from the message at the bottom, or with `Ctrl+Z` for ten minutes after, step by step. That includes repeating events, tasks, colors and imports. Click outside the editor (or the small card) to close it without saving; Undo brings back what you typed. Closing the whole window with something unsaved tells you first.
- **Double-click** an event or task to open the full editor. **Right-click** it to edit, duplicate, delete or color it, make it a task, or open it in Google Calendar. **Right-click an empty time** for "New event" or "New task" there.
- The full editor, like Google's "More options" page:
  - date, time and all-day
  - **repeat**: Google's presets plus custom rules (every N days, weeks, months or years; weekdays; "on day 9", "on the second Wednesday" or "on the last day"; ends never, on a date, or after N times)
  - **Google Meet**: add or remove a link
  - **notifications**: any mix of the calendar's defaults, one **when it starts**, one **when it ends**, and others some time before (popup or email). Google allows 5 per event, plus the one at the end, which only this app has.
  - **guests**: add or remove guests (people from your other events are suggested), mark them optional, and set permissions (modify, invite others, see guest list). Invitations and updates are emailed.
  - what else is **at the same time**, busy/free, visibility (default, public or private), calendar, color, location, description, attachments
- **Repeating events**: choose *only this event*, *this event and future events*, or *all events* when you save, move, color or delete one, and when you answer an invitation. Move one to another day and its rule follows ("weekly on Monday" becomes "weekly on Tuesday"). A whole series can move to another calendar.
- **Without internet** you can go on: changes are kept and saved as soon as it's back.

### Event details

- Click an event for its time, repeat rule, location (opens in Maps), Google Meet button, guests and their answers, description, attachments, notifications and calendar, and to **answer an invitation** (Yes / No / Maybe)
- Links in descriptions are clickable, including ones hidden behind link text (only web links open)
- **Email guests** opens a new mail to everyone invited
- **Event labels** like Google Calendar's (Gym/Exercise, Work, Finance…): named colors in the right-click menu and the editor. The pencil in that menu renames, recolors, adds or removes them.
- **Attachments**: "Add attachment" in the editor uploads a file to your Google Drive and attaches it to the event (the same way Google Calendar does). You can also drop files on the open event.

### Finding things

- **Search** (`/`) as you type, across all visible calendars and your tasks, two years back and ahead, with what's coming first
- **Go to date** (`G`, or click the month's name): type a day, or choose one

### Calendars

- Show or hide each one. Right-click it (or use its ⋮) for "Display this only", its **color**, its **name**, its **default notifications**, and to remove or delete it.
- **Birthdays** have their own entry with a color and a checkbox, like on Google's website, including those of your Google contacts. Right-click it, or any day, to add one: a name and a day are enough, and it's there every year.
- **Create a new calendar**, or **subscribe** to one by email, ID or link (the + next to "Other calendars")
- **Holiday calendars**: add a country's holidays, or Jewish, Christian, Muslim or Hindu holidays, from a list
- **Import** the events in an .ics file (from Outlook, Apple Calendar or another account) into one of your calendars, repeating events included. Choose the file, or drop it on the calendar. Importing the same file again updates them instead of adding them twice, and an import can be undone.

### The rest

- Settings (`S`): notifications, weekends, declined events, week numbers, week start, 24-hour time (the default) or AM/PM, default event duration, **Speedy meetings** (new events end 5 or 10 minutes early), hour height, theme, sign out
- Google Calendar keyboard shortcuts: `T` today, `D` `W` `M` `X` `A` `Y` (or `1` to `6`) views, `J`/`K` (or arrows) next/previous, `C` create, `E` edit, `Del` delete, `/` or `Ctrl+F` search, `G` go to date, `R` or `F5` refresh, `S` settings, `L` plan my days, `Ctrl+Z` undo, `?` list of shortcuts. They work with a Hebrew keyboard, too.
- **Right-to-left text** (Hebrew, Arabic), including lines that mix Hebrew with English and numbers, using the Unicode bidi algorithm. In text boxes, clicking, dragging, ←/→ and the selection highlight follow the text as it appears on screen.
- **Smooth transitions**: dialogs and popups fade and grow in, the calendar slides when you go to the next or previous week, views fade when you switch, and the sidebar slides open and closed. Each takes about a sixth of a second, and nothing is redrawn once it ends.
- Syncs every 5 minutes and when you come back to the window, plus an on-disk cache so the window shows your week instantly on launch. Offline, it shows your saved events and says so once, instead of an error every sync.
- The window opens where you left it, at the same size

### Day planner

**Plan my days** (under Create, or `L`, or a right-click on a day) builds a schedule from what you want to do and adds it to your calendar. Your settings are on the left and the days on the right, with your events in them. The plan is made again whenever you change something.

- **When:** today, tomorrow, the next 7 days or any 1 to 62 days (and which weekdays), the hours of your day, and the most to plan per day.
- **What:** each activity has a length, how often it comes up (**every day**, **most days**, **some days**, **now and then** or **on set days**), a time (morning, afternoon, evening, any, or **at a set time**, which is good for meals) and a color. **Pick one of** takes an optional list, such as different games: each session is one of them, and every one comes up before any repeats. Untick an activity to leave it out for now. Names can be Hebrew. Each one says how much of it was planned, or why it wasn't.
- **Every day is different:** which activities come up, how long they run and their order are picked at random. **Shuffle** (`S`) makes another plan, for all days or just the one your mouse is over. To get exactly the lengths you gave, turn off **Make each day different** under **More settings**.
- **Change it by hand:** drag a session to move it (also to another day), pull its edge to stretch it, click it for its menu, and click or drag over a free time to add something there. What was in the way moves aside. What you changed stays when you shuffle. `Ctrl+Z` and `Ctrl+Y` undo and redo everything.
- **Around your events:** it plans around the events in your visible calendars (busy, timed and not declined) and tasks with a time, and skips time that has already passed. When something changes in your calendar, the plan makes room for it.
- **Add to calendar** creates the events in the calendar you pick, with the notifications you tick under **More settings**: when each starts, when each ends, the calendar's defaults, others some time before, or any mix. **Undo** takes them out again and brings back anything they replaced. If you open those days again you get the same plan to change, and only the differences are sent. It never touches other events. If something goes wrong halfway, it's all put back (or you're told what may be left), and closing the window doesn't cut it short: it finishes first.
- **More settings:** session length, breaks, packed early or spread out, notifications, and whether to replace what you planned before.

Planned events carry a private `dayplanner` tag, the same one an earlier standalone planner script used, so events from either are recognized. Settings are saved in `%APPDATA%\gcal-rs\planner.json`.

### Google Tasks

Tasks with a date appear in a **Tasks** calendar (toggle it in the sidebar). Click the circle on one to tick it off, or click its name to see, edit or delete it. To create one, press **Create** and switch the card from **Event** to **Task**: pick a date, optionally a time, a repeat rule, a list and notes.

**Tasks only reach Google Tasks when their time comes.** Google Tasks normally shows a task as soon as it exists, whatever its date. Here, a task dated in the future, or a repeating task, is kept locally (`scheduled_tasks.json`) and shown in the calendar. The background helper adds it to Google Tasks at its date and time. For example, a task for Saturday Dec 12 at 15:15 appears in Google Tasks on Dec 12 at 15:15, not before. A repeating task adds each occurrence on its own day. The task popup also has **Add to Google Tasks now** and, for repeating tasks, **Skip this one**. Changing or deleting a repeating task asks which ones, like events do.

**Overdue tasks** are listed in the sidebar, with **Move all to today**. **Tasks without a date** can't appear on a day, so they're there, too. Tick one to complete it, or click it to open it and give it a date.

Google shares only the date of its tasks with other apps, not their time or how they repeat. For a task that was made in Google Calendar you can set both here (they're remembered on this PC), and its upcoming repeats show up in your calendar.

**Convert an event into a task** with the task button in its popup, or **Convert to task** in its right-click menu. The task editor opens with the event's title, date, time and notes (and its location). A repeating event gives a repeating task with the same repeat, skipping the same days the event skipped; a repeat that ends after a number of times ends on the same last day. Saving removes the event from the calendar (for a repeating event: this occurrence and the following ones, so past ones stay). Uncheck **Remove the event** to keep it. The event only goes once the task is there, and Undo brings it back.

**Drag a task** to another day, or to another time in the day and week views, like an event. Tasks with a time also get a reminder notification at that time.

For a task that is already in Google Tasks with a future date (for example one created in Google Calendar), the popup offers **Hide it until its date and time…**. That removes it from Google Tasks and schedules it again.

This needs the PC on, because the helper does the adding. If the PC is off at that moment, the task is added the next time Windows starts.

### Today widget

Today's events and tasks in a small window on your desktop. Switch it on in **Settings → General → Today widget**, or with a right-click on the calendar icon in the tray.

<img src="docs/screenshots/widget.png" alt="The today widget in the light and the dark theme: all-day events, the event that's on now, and what comes next" width="600">

- **Put it anywhere:** drag it by any part of it, and pull its left or right edge to make it wider or narrower. It's still there after a restart.
- **Pin it** to keep it on top of your other windows (it steps aside for full-screen games and videos). Without the pin, other windows cover it, and `Win`+`D` shows it with the desktop.
- **At a glance:** what's on now and how long it still takes, what's next and when, all-day events and tasks. What's over is dimmed, and when nothing more is left, it says what's first tomorrow.
- **Click an event** to see its details in the calendar. A quarter of an hour before a video call, a button to join it appears.
- **Click a task's circle** to tick it off right there. Another click takes that back.
- **Right-click** it to lock its place, or to hide it.

It shows the calendars that are visible in the app, in the app's theme. The background helper draws it, so the app itself doesn't have to run.

### Notifications, even when the app is closed

`gcal.exe --background` is a separate headless mode: no window, no UI toolkit, and about **3 MB of private memory**. It:

- puts a calendar icon in the tray and starts with Windows (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `gcal-rs notifications`)
- syncs what's coming every 4 minutes, and right away when you change something in the app
- shows a Windows notification when an event's popup reminder is due (each event's own reminders, or the calendar's defaults), and when an event ends if you asked for that, with optional sound. Notifications have a **Snooze** button (from 1 minute to an hour, or **until it starts**; your default is always one of the five choices Windows allows), **Dismiss**, and **Join** for events with a Meet link. Clicking the notification opens that event in the calendar.
- keeps them tidy: a newer notification takes the place of the older one about the same event ("In 10 min", then "Now", then "Time's up"), and when one event ends just as the next one starts, both come together with one sound. Windows shows three reminders at a time, so when it's full, the oldest moves to the notification center.
- shows reminders you missed while the PC was off or asleep, if they still matter: the event hasn't ended yet, or it's a task for today. Popups that were still open when it was turned off come back, too.
- adds scheduled tasks to Google Tasks when they come due, and tells you with a notification
- shows the today widget, if you switched it on
- says what's on now and what's next when you point at the tray icon. Its menu: Open Calendar, Today widget, Sync now, Pause for 1 hour or until tomorrow, Turn off notifications, Quit

**Customize them** in Settings → Notifications:

- **Every event:** also notify when it starts, when it ends, or both, besides the notifications each event has.
- **Style:** Windows' own notification, or a **Calendar popup** drawn by the app. Windows decides where its notifications go and how they look; the popup is yours to place and color.
- **Popup position:** any corner, top or bottom center, or the middle of the screen, on the main screen or whichever screen the mouse is on. Several reminders stack.
- **Popup look:** light, dark, the app's theme, filled with the event's color, or a custom color; small, normal or large; rounded or square corners; slide-in, fade-in or no animation. It can stay until you close it or go away after 8 seconds to 5 minutes (the timer pauses while the mouse is over it). It never takes the keyboard focus, and it waits while a full-screen game, video or presentation is running.
- **Sound:** Windows' notification sound, one of several built-in Windows sounds (chimes, ding, alarm, ringing phone…) or your own WAV/MP3 file, with a volume slider and an option to keep playing until you snooze or dismiss (popup style).
- **Snooze:** the popup's Snooze button uses your default; the arrow next to it offers 1, 2, 3, 5, 10, 15 or 30 minutes, 1 hour or 2 hours, and **until it starts**. The default can be anything from 1 minute to 2 hours.

**Birthdays** come a week before and on the day, at 9:00. For those you add here it's also the day before, because Google doesn't let other apps set the one on the day: that one is only on your PC, and your phone gets the other two.

**The one when an event ends** comes only from this app, on your PC: Google can't notify at the end of an event, so your phone won't show it. It's saved on the event (a private `notifyAtEnd` property), so your other PCs with this app show it too. The rest are ordinary Google notifications that also reach your phone, except the ones from the **Every event** switches, which are for this PC.

Notifications are on by default after sign-in. To turn them off, uncheck **Settings → Desktop notifications** or use **Turn off notifications** in the tray menu. Either one stops the helper and removes it from startup, unless the today widget is on or scheduled tasks are still waiting. In that case it stays running silently for those. Signing out stops it. **Settings → Notifications → Show a test notification** shows what a reminder looks like.

## How it stays small

- **UI:** [egui](https://github.com/emilk/egui), an immediate-mode GUI. It repaints only when something changes, plus once every 30 s for the clock line.
- **Rendering:** `src/raster.rs` is a small CPU triangle rasterizer that draws egui's meshes into a plain Win32 window via [softbuffer](https://github.com/rust-windowing/softbuffer), which uses GDI. No OpenGL, Direct3D or WebView is ever loaded into the process. Only the part of the picture that changed is drawn and copied again, which usually takes 1 to 3 ms (a full repaint takes about 6 ms at 1240×820).
- **Fonts:** Segoe UI and Segoe Fluent Icons are read from `C:\Windows\Fonts` instead of being bundled.
- **Networking:** [ureq](https://github.com/algesten/ureq), a blocking client with rustls. Short-lived threads do the network work and the UI thread never waits on them.
- **Auth:** standard OAuth for desktop apps. Your default browser opens, Google redirects to `127.0.0.1:<random port>`, and PKCE protects the exchange. The refresh token is stored in **Windows Credential Manager**.

## Setup (one time)

Google requires every desktop app to have its own OAuth client. It's free:

1. Open [Google Cloud Console](https://console.cloud.google.com/) and create a project.
2. **APIs & Services → Library**: enable **Google Calendar API**, **Google Tasks API** and **Google Drive API** (Drive is only used to upload attachments; the app can see only the files it uploaded).
3. **OAuth consent screen**: choose External and add your own Gmail address as a test user.
   *Apps left in "Testing" get refresh tokens that expire after 7 days. Click **Publish app** to avoid signing in weekly. Google doesn't need to verify an app that only you use; you'll just see an "unverified app" warning once.*
4. **Credentials → Create credentials → OAuth client ID → Desktop app → Download JSON**.
5. Put the downloaded `client_secret_….json` in `%APPDATA%\gcal-rs\`. The app shows this path and has an **Open folder** button.

Then click **Sign in with Google**.

If you signed in before Tasks and attachments existed, the app shows a **Reconnect** banner. Click it once to grant the new permissions. If an API is still switched off in your project, the banner links to the page that turns it on.

You can also set `GCAL_CLIENT_ID` and `GCAL_CLIENT_SECRET` as environment variables, or at build time to bake them into the exe.

## Build

Requirements: Windows 10 or 11, [Rust](https://rustup.rs) and the Visual Studio C++ build tools. `rust-toolchain.toml` selects the MSVC toolchain.

```powershell
.\build.ps1          # release build -> target\release\gcal.exe
.\build.ps1 test     # tests, no window or account needed
```

`build.ps1` is a thin wrapper around `cargo build --release`. It picks a Visual Studio install that has the x64 desktop libraries, so you don't hit `LNK1104: cannot open file 'msvcrt.lib'`.

Try the UI without a Google account:

```powershell
target\release\gcal.exe --demo
```

## Files

Everything the app writes is in `%APPDATA%\gcal-rs\`:

- `settings.json`: view, theme, notification and calendar visibility settings
- `planner.json`: your activities and settings in Plan my days
- `widget.json`: whether the today widget is on, and where
- `notified.json`: which reminders were already shown (so a restart doesn't repeat them), and `snoozed.json`: those that come again later
- `scheduled_tasks.json`: tasks waiting for their date and time before they're added to Google Tasks, and `task_meta.json`: the times and repeats that Google doesn't share
- `icon.png`: the icon Windows shows on notifications
- `cache.json`: events from about 2 months back to 3 months ahead, for instant startup, and `upcoming.json`: the reminders and events of the next two days, for when the PC starts without internet (both deleted on sign-out)
- the refresh token is in Credential Manager under `gcal-rs`, not in a file

If one of these can't be read, the app keeps a copy (`….bad.json`) and goes on with what it can read.

Sign out from Settings (⚙). This revokes the token and clears the cache.

## Code layout

| File | Purpose |
|---|---|
| `src/main.rs` | entry point (`--background` runs the notifier), window setup, single instance |
| `src/icon.rs` | the app/tray icon, drawn in code |
| `src/notify.rs` | background helper: tray icon, reminders, adds scheduled tasks, autostart |
| `src/remind.rs` | which notifications an event has, and the checkboxes for them |
| `src/toast.rs` | Windows notifications with Snooze / Dismiss / Join, app identity registration |
| `src/popup.rs` | the app's own reminder popups (Win32 + GDI): position, colors, size, animation, snooze |
| `src/widget.rs` | the today widget (Win32 + GDI): what it says, its window, dragging and pinning |
| `src/handoff.rs` | showing an event in the calendar that was clicked in the widget or a notification |
| `src/sound.rs` | reminder sounds (Windows sounds or your own file) with volume and repeat |
| `src/notifyui.rs` | Settings → Notifications: style, popup look and sound |
| `src/tasks.rs` | Google Tasks model, the local schedule of not-yet-due tasks, and the requests a change to a task takes |
| `src/taskui.rs` | tasks in the calendar, task popup and editor mode, permission banner |
| `src/quick.rs` | the small card for a new event, and the block that goes with it |
| `src/editor.rs` | the event editor (repeat, Meet, reminders, guests…) |
| `src/birthdays.rs` | birthdays: their own entry in the list, what Google allows for them, and their editor |
| `src/inputs.rs` | times and days typed by hand |
| `src/files.rs` | choosing files, attachments, and files dropped on the window |
| `src/html.rs` | event descriptions: shown and edited as text without losing their formatting |
| `src/edits.rs` | what a change to an event means for Google: the requests that make it, and those that undo it |
| `src/changes.rs` | changes on their way to Google, one after another; they wait while there's no internet |
| `src/recur.rs` | RRULE parsing, description and editing |
| `src/bidi.rs` | right-to-left / mixed-direction text layout |
| `src/backend.rs` | winit event loop + egui-winit input + softbuffer presentation |
| `src/raster.rs` | CPU rasterizer for egui meshes |
| `src/auth.rs` | OAuth loopback + PKCE, Credential Manager |
| `src/api.rs` | Google Calendar v3 REST (events, search, insert, patch, move, delete, restore, calendar list), Google Tasks, Drive upload |
| `src/app.rs` | state, sync, recurring-event scopes, undo, top bar, sidebar, popup, dialogs |
| `src/calendars.rs` | the list of calendars: colors, names, default notifications, adding and removing |
| `src/views.rs` | day/week/custom grid, month, year, schedule, search results, mini month |
| `src/planner.rs` | day planner: makes the plan |
| `src/planui.rs`, `src/plangrid.rs` | day planner: its window, and the days in it |
| `src/plansave.rs` | day planner: puts a plan into the calendar and takes it out again |
| `src/hebcal.rs`, `src/clockui.rs` | Hebrew dates; world clock and secondary time zone |
| `src/tz.rs` | Windows' time zones, found by city |
| `src/ics.rs`, `src/importui.rs` | .ics import, holiday calendars |
| `src/model.rs` | event model, colors, date helpers |
| `src/theme.rs` | palette, fonts, egui style |
| `src/anim.rs` | short transitions for dialogs, popups, views and the sidebar |
| `src/outside.rs` | everything that opens outside the window (links, folders); tests only write down what would open |
| `src/demo.rs` | the made-up events of `--demo` |
| `src/uitest.rs` | runs the whole app without a window, for the tests in `viewtest.rs` (views, cards, dialogs), `edittest.rs` (changes to events, with a pretend Google Calendar), `tasktest.rs` (tasks), `birthdaytest.rs` (birthdays), `plantest.rs` (the planner) and `nettest.rs` (everything over HTTP, with a pretend Google on this PC and a connection that keeps breaking off) |

Debug aid: set `GCAL_TRACE=1` to log per-frame render times to `%APPDATA%\gcal-rs\trace.log`.

## Not implemented yet

- Multiple Google accounts at once
- Working location / out-of-office / focus-time event types (they are shown, but can't be created)

## Privacy

- calendar-rs has no server of its own, no analytics and no telemetry. It talks only to Google's APIs (`googleapis.com`, `oauth2.googleapis.com`), using an OAuth client that **you** create in your own Google Cloud project.
- Your sign-in token is stored in Windows Credential Manager; cached events and settings stay in `%APPDATA%\gcal-rs\` on your PC. Signing out revokes the token and deletes the cache.
- No OAuth client ID or secret ships with this repository or the exe. Never commit your `client_secret_….json`; `.gitignore` excludes it.
- Drive access uses the narrow `drive.file` scope: the app can see only files it uploaded itself as attachments.

## Legal

calendar-rs is an independent, unofficial project. It is **not affiliated with, endorsed by, or sponsored by Google LLC**. Google, Google Calendar, Google Tasks, Google Meet and Google Drive are trademarks of Google LLC; they are used here only to describe what the app works with.

The app uses only Google's official, public REST APIs with standard OAuth consent. It does not scrape web pages, bypass any access control or use private endpoints. Your use of those APIs is subject to the [Google APIs Terms of Service](https://developers.google.com/terms) and the [Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy), as with any app you register in Google Cloud.

No Google artwork, logos or fonts are included: the icon is drawn in code, and the UI font (Segoe UI) is loaded from your Windows installation. Third-party Rust crates are used under their own licenses (MIT and/or Apache-2.0 for the main dependencies; see `Cargo.lock`).

The code is released under the [MIT License](LICENSE). It is provided as is, without warranty.
