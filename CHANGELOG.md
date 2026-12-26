# Changes

## 0.8.3

**Fixed**

- Uploads over 2 MB were refused with "The file couldn't be saved", which stopped nearly every audiobook, whichever app sent it. Books of any size upload now

This is also the first download with the 0.8.2 changes: the tidier menu, the fuller stats and the year in review.

Download the file for your machine below: `windows-x86_64.zip` for Windows, `linux-x86_64.tar.gz` for most NAS and Linux machines, or `linux-arm64.tar.gz` for ARM. The Linux ones include the files for Docker. Your data carries over as it is.

## 0.8.2

**A tidier menu**

- Design and Manage are now inside Settings, so the menu has one entry for all of it. Settings is grouped into You, Library, People and Server
- On a computer the list stays beside the page you're on. On a phone you pick from the list and go back to it
- Playback, your account and your signed-in devices have their own pages
- Old links and bookmarks to Design and Manage still work

**Fuller stats**

- **You:** days listened, this week, daily average, best day, days in a row, and a square for every day of the last year
- **Year in review:** your year, and the server's for administrators, with a picture to save or share in the colours of your design. Apps that ask for Audiobookshelf's year in review get it too
- **Your library,** for administrators: size, length, top genres and authors, and the longest and largest books
- **History:** everything you've listened to, not only the last ten
- Under Settings > Listening, choosing one person shows their stats as well

Download the file for your machine below: `windows-x86_64.zip` for Windows, `linux-x86_64.tar.gz` for most NAS and Linux machines, or `linux-arm64.tar.gz` for ARM. The Linux ones include the files for Docker. Your data carries over as it is.

## 0.8.1

**Fixed**

- The progress line sits on the top edge of the player again, instead of floating above it across the covers
- Adding a library while another one is being scanned: the form no longer closes and empties itself every few seconds

Download the file for your machine below: `windows-x86_64.zip` for Windows, `linux-x86_64.tar.gz` for most NAS and Linux machines, or `linux-arm64.tar.gz` for ARM. The Linux ones include the files for Docker. Your data carries over as it is.

## 0.8.0

**Logs, and the settings that were missing from the web page**

- **Logs:** see what the server is doing as it happens, search it, show only problems, and download it. Apps that read Audiobookshelf's log get it too
- **General:** watching for new files, subtitles from folder names, covers for new books, and words to ignore when sorting
- **Libraries:** edit the name, folders, order, scan times, when a book counts as finished, and where details come from
- **People:** edit roles, rights, and which libraries and tags someone can see
- **Listening:** who is playing what now, and everyone's history
- **API keys, tags and genres, and your own book sources** each have a page
- **Signing in:** a message on the sign-in page, and more single sign-on options

**Fixed**

- Looking for a cover when a new book has none now works. The setting was accepted before but did nothing
- Switches that are off can be seen in every design

Download the file for your machine below: `windows-x86_64.zip` for Windows, `linux-x86_64.tar.gz` for most NAS and Linux machines, or `linux-arm64.tar.gz` for ARM. The Linux ones include the files for Docker. Your data carries over as it is.

## 0.7.0

The first public release. It's early, so try it next to your current server rather than instead of it.

**Which file to download**

- **Windows:** `windows-x86_64.zip`. Unpack it and double-click `rustshelf.exe`. Windows may warn that the publisher is unknown, because the program isn't signed. Scanning needs ffmpeg: `winget install Gyan.FFmpeg`
- **Linux or a NAS:** `linux-x86_64.tar.gz`, or `linux-arm64.tar.gz` for ARM machines such as a 64-bit Raspberry Pi. Both include the files for Docker.

`SHA256SUMS.txt` lets you check a download.

**New for Windows**

- Opens your browser when you double-click it, and explains itself if it can't start
- `rustshelf --background` runs it without a window, `rustshelf stop` stops it, and `rustshelf autostart on` starts it when you sign in
- Keeps its files in your own user folder
- Library folders can be on a network share, such as `\\nas\audiobooks`, or a whole drive
- Moved and renamed book folders are recognised, so your place is kept
