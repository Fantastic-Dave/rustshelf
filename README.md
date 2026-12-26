# rustshelf

A small server for your Audiobookshelf library: one file to run, a few tens of megabytes of memory, and a few database files instead of a folder per book. It speaks the Audiobookshelf 3.0.1 API, so existing apps can use it.

It's an independent project, not made or endorsed by Audiobookshelf.

This is an early version. **Try it next to your current server, not instead of it,** and give it read-only access to your audiobooks until you trust it.

If both servers run at once and a podcast downloads new episodes by itself, turn that off in one of them.

## Download

Get the file for your machine from [Releases](https://github.com/Fantastic-Dave/rustshelf/releases/latest): Windows, Linux, or Linux on ARM.

## Windows

1. Unpack the zip somewhere it can stay, such as `C:\Users\<you>\rustshelf`.
2. Install ffmpeg, which reads the audio files: `winget install Gyan.FFmpeg`. Or put `ffmpeg.exe` and `ffprobe.exe` next to `rustshelf.exe`.
3. Double-click `rustshelf.exe`. Your browser opens at `http://localhost:13378`. Closing the window stops the server.

The program isn't signed, so Windows may say the publisher is unknown. Choose More info, then Run anyway, if you downloaded it from here. When the firewall asks, allow private networks so your phone can reach it.

To run it without a window, open a terminal in that folder:

    .\rustshelf --background
    .\rustshelf stop
    .\rustshelf autostart on

The last one starts it whenever you sign in to Windows, and `autostart off` undoes that. In the background it writes what it's doing to `rustshelf.log`, in its data folder.

Write library folders as `D:\Audiobooks` or `\\nas\audiobooks`. A mapped network drive also works, but not before you've signed in.

## Start without Audiobookshelf

Run `rustshelf`, open `http://<this machine>:13378`, and choose a name and password. Then add a library under Settings.

## Bring your Audiobookshelf library

1. In Audiobookshelf, go to Settings > Backups, make a backup and download it.
2. Import it. The backup is only read, never changed.

       rustshelf import 2026-12-24T0605.audiobookshelf

3. Start the server.

       rustshelf serve --map /audiobooks=/mnt/nas/audiobooks

   `--map` says where a library folder is on this machine. You need it if Audiobookshelf ran in Docker, or on another computer. Repeat it for each folder. The import lists any folder it can't find.

4. Open `http://<this machine>:13378`, or point your app there. Sign in with your usual username and password.

If your account only ever used single sign-on, it keeps working once rustshelf's address is added at the sign-in service. To use a password instead, stop the server and run `rustshelf passwd <username>`.

You can also import straight from a config folder: `rustshelf import /path/to/config --metadata /path/to/metadata`.

`rustshelf help` lists every option. To use HTTPS or reach it from outside your home, put it behind a reverse proxy that passes WebSockets through, the same as for Audiobookshelf.

## Docker

Good for a NAS that already runs Audiobookshelf in Docker. Unpack the Linux download for your machine on the NAS. It holds the program, a `Dockerfile` and a `docker-compose.yml`, and these steps run in that folder.

1. The program doesn't run as root. Put the number of a NAS user in `user:` in `docker-compose.yml` (type `id <name>` on the NAS to see it). That user has to be able to read the audiobook folders and own the data folder: `mkdir -p data && sudo chown -R 1000:1000 data`, with your own numbers. If you're updating from 0.4, do the `chown` too.
2. In the same file, copy the audiobook folder lines from your Audiobookshelf container. If the part after the colon stays the same, you don't need `--map`.
3. Put your backup in a folder called `import`, next to that file.
4. Import it, then start:

       docker compose build
       docker compose run --rm rustshelf import /import/<backup file name>
       docker compose up -d

It answers on port 13379, so it doesn't clash with an Audiobookshelf on 13378. To set a password:

    docker compose run --rm rustshelf passwd <username>

## Where things are kept

All in `rustshelf-data`, or the folder given with `--data`. On Windows it's `%LOCALAPPDATA%\rustshelf`, unless there's a `rustshelf-data` folder where you start it:

| File | Holds | If you lose it |
|---|---|---|
| `library.db` | Books, users, progress, history, settings | Restore it from a copy, or import again |
| `artwork.db` | Original covers and author photos, each picture once | Covers beside the audiobooks come back by themselves. Others need a new import |
| `extra.db` | Log, security log and settings, and the key for protected backups | You start with an empty log, and set the security options again |
| `cache.db` | Resized covers, 200 MB at most by default | Nothing, it rebuilds itself |

Under Settings > Backups you can make backups, schedule them and go back to one. They are normal Audiobookshelf backups, so Audiobookshelf 3.0.1 can open them too. You can also protect them with a password: then only rustshelf can open them, and nobody can if the password is lost. Each backup can be copied to a second folder, such as a USB drive. Keep these files on a local disk: SQLite isn't safe on a network share. The audiobooks can be on a NAS.

Three folders appear when they're needed: `backups`, `uploads` (emptied after each upload) and `originals`. The last one holds copies of audio files from before their tags were changed or they were joined into an M4B. It can get large, and it's safe to delete once you're happy with the result.

`library.db` keeps Audiobookshelf's own layout. Everything rustshelf adds to it starts with `rs_` and is left out of backups.

While a book is being converted for an app that can't play it, ffmpeg's pieces go in the system's temp folder. They are removed when playback ends.

## What works

- Signing in with a password, an API key, or Google, Authelia, Authentik and other OpenID Connect services
- Scanning for new, changed, moved and removed books and podcasts, by hand, on a schedule, or by itself when files change. If a library folder is gone or suddenly empty, nothing in it is marked as missing
- Libraries, search, filters, sorting, collapsed series, home shelves, series, authors, narrators, stats
- Editing details, covers, chapters and track order, and matching with Audible, Google Books, iTunes, Open Library, FantLab and your own providers
- Playing and seeking, ebook files, and conversion with ffmpeg if it's installed
- Progress, bookmarks, listening history, offline sync, collections and playlists
- Podcasts: adding, downloading, automatic downloads, OPML
- Uploads, zip downloads, writing details into audio files, and joining a book into one M4B
- Managing people, permissions, libraries, settings and backups
- Live updates over WebSocket
- A web page for listening, browsing, editing and everyday management, for computers and phones

Scanning, tags, covers inside files and M4B need ffmpeg. The Docker image includes it.

These need write access to the audiobook folders: uploads, podcast downloads, writing details into files, making M4Bs, and deleting files.

## On your phone, and without a connection

Open the page in your phone's browser and choose Add to Home Screen (Safari) or Install app (Chrome, Edge). It then opens like an app.

To take a book with you, open it and choose Keep on this device from its menu. You can then listen and read without a connection, and your place is handed over when the server answers again. Browsers only allow this at an address that starts with `https://`. On Tailscale, `tailscale serve --bg 13378` (or your Docker port, 13379) gives your server one that works on your own devices.

Signing out removes the kept books from that device. Phones may also clear them when they run out of space.

## Sharing one book

An administrator can choose Share this book by link from a book's menu. Whoever has the link can listen to that book, and nothing else, until it ends. That is 7 days unless you choose otherwise, and you can end it sooner. Links are made from home or Tailscale only, and are listed under Settings > Security. They only work for people who can reach your server, so not for outsiders if you only use Tailscale.

## Designs

![The six designs](docs/designs.png)

The web page has the six designs of the RustyAudiobooks Android app, each with a day and a night version: Original, Classic (wooden shelves, after the original Audiobookshelf), Rusty, Ink, Dusk and Botanic. Pick one under Settings > Design, or before signing in. The layout is a separate choice, so any design can use cards, shelves or compact lists. Each browser remembers its own.

## Stats

Stats shows your listening by day, week and year, and your whole history. Year in review sums up a year and can be saved as a picture, tall or wide. Administrators also get a year for the whole server, and a page about the library they're in.

## Logs

Settings > Logs shows what the server is doing, as it happens. You can search it, show only problems, and download it. Lines are kept for 7 days in the database, not in files. If you're chasing a problem, switch What gets written down to every request. Passwords, sign-in keys and the addresses of shared books are never written down.

## What doesn't yet

Anything here answers "This isn't in rustshelf yet":

- Sharing books as RSS feeds. Links to one book work, but only the ones made in rustshelf, not Audiobookshelf's own
- Email, sending ebooks to e-readers, and notifications
- Year in review
- Covers and details from CBR comics
- Live updates for clients that can only use long polling

The reader opens EPUB, PDF and CBZ. MOBI, AZW3 and CBR still download.

## Opening it to the internet

1. Set it up first, from home. A new server refuses setup from outside, and closes setup an hour after it starts.
2. Put it behind a reverse proxy with HTTPS (Caddy, Nginx Proxy Manager, Traefik, Cloudflare Tunnel). Don't forward a router port straight to rustshelf: without HTTPS, passwords can be read on the way.
3. The proxy has to pass on `X-Forwarded-For` and `X-Forwarded-Proto`, which most do by themselves. With two proxies in a row, such as Cloudflare in front of nginx, start rustshelf with `--proxies 2` (or `RUSTSHELF_PROXIES=2`). Then sign-in limits count the visitor, not the proxy.
4. Mount audiobook folders read-only (`:ro`) unless you need uploads, podcast downloads or tag writing.
5. Give administrator rights only to people you'd trust with everything. An administrator can change sign-in settings and restore backups, so they can always reach the main account.

What rustshelf does by itself:

- Keeps management at home. From a public address, administrators can listen and browse, but can't change settings or people, delete books, or reach backups. Home addresses and Tailscale count as home. The switch is under Settings > Security.
- Keeps a security log: sign-ins, blocked guessing and changes by administrators. New devices and important changes give an alert on the page, and can be sent to ntfy, Discord or Slack.
- Uses links that work once for downloads, so a sign-in never ends up in an address, a history or a proxy's log.
- Lists every signed-in device under Settings > Account and devices, and signing one out ends its access at once.
- Slows guessing: 10 wrong passwords from an address, or 30 for an account from unfamiliar addresses, and it stops listening for ten minutes. Addresses you've signed in from before aren't held up by strangers.
- Ends all other sign-ins when a password changes, and any sign-in whose old token turns up again.
- Leaves the signing key and open sign-ins out of backups. They still hold everyone's scrambled passwords and your single sign-on secret, so keep them private.
- Only follows links from people and podcast feeds to public internet addresses, and only lets ffmpeg open local audio files.

Covers can be seen without signing in by anyone who knows their long random address, as in Audiobookshelf.

If every visitor seems to come from one home address, your reverse proxy isn't passing on `X-Forwarded-For`. Fix that first, or strangers count as home. Settings > Security shows which address you're coming from.

`library-check.yml` compares the libraries it's built from with the public list of known security problems every Monday.

## Single sign-on

Set it up under Settings > Signing in, which shows the return addresses to give the service. For phone apps, add the app's own return address there too. If the service uses a certificate you made yourself, point the `SSL_CERT_FILE` environment variable at it.

## Differences from Audiobookshelf on purpose

- A user limited to certain tags doesn't see untagged books inside collections. Audiobookshelf hides those books everywhere else.
- Edits and covers are kept in the database, never as extra files next to your audiobooks.
- Covers are never enlarged beyond their original size.
- Other websites can't show rustshelf inside their own pages or call it from a browser, and there's no setting to allow it.
- When someone jumps ahead in a converted book, the server moves ffmpeg and waits for it, rather than telling the app to start again.

## Build

Needs Rust and a C compiler. On Windows, that's the Visual Studio Build Tools with C++.

    cargo build --release

On Linux, this makes one file that runs on any distribution, like the one in the releases:

    RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --target x86_64-unknown-linux-gnu

GitHub builds and tests the releases for Linux on x86 and ARM (such as a 64-bit Raspberry Pi), and for Windows. To make one, set the version in `Cargo.toml`, describe it in `CHANGELOG.md`, and publish a release on GitHub with a new tag such as `v0.7.0` (or push that tag). The files are added to it once every test has passed. `python tests/smoke.py <program>` is the test each of them has to pass.

## Licence

GPL-3.0, like Audiobookshelf, whose behaviour and API this follows. The fonts in `web/fonts` are under the Open Font License, and PDF.js in `web/pdf` is under the Apache License 2.0.
