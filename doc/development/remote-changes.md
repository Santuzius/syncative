# Remote changes

A sync pass needs the remote state of its folder. Listing it costs one request per folder, so a pass lists only when it has to (`src/engine/folder/remote_view.rs`).

## The rule

- `sync_items` records the last synced state of every item. After a pass whose remote side matched it item for item ("level"), it also holds the remote state.
- Such a pass stores the backend's change cursor in `sync_dirs.remote_cursor`, together with the time of its last full listing and which paths were left out (exclusions, nested sync folders, hidden folders).
- The next pass asks the backend what changed since the cursor (`BackendClient::changes`):

| Answer | The pass |
|---|---|
| Nothing changed | takes the remote side from `sync_items` and lists nothing |
| These items or folders changed | fetches only those and puts them on top of `sync_items` |
| Can't tell | lists the folder in full |

- A pass that doesn't end level keeps the older cursor, so the next one fetches the same changes again. Applying them twice is harmless: each change states where an item stands, not a step from where it stood.
- A folder whose cursor stayed behind gets the answers kept since then (see [One answer per remote](#change-sources)), which show items as they were when fetched: a folder created in one and renamed before the next appears under both names in turn. A folder that a change shows as new or moved in is therefore listed with its content only after all changes are in, at the path it ended up at; one gone even then makes the pass list in full.
- Other left-out paths, rows without a recorded kind and, for rclone remotes, a full listing older than an hour make the pass list in full.
- Rows record whether the remote item is a folder (`is_dir`), its provider ID (`remote_id`: Proton's link ID, Google Drive's file ID, OneDrive's item ID) and, for folders, a change tag (`remote_tag`, Nextcloud's ETag). The tag is written only by a level pass: a tag newer than the rows would hide changes below the folder that the rows don't have yet.

## Change sources

A pass asks `syncative::changes_since`, one call for every backend; `SourceOf` in `src/go/rclone/changes/changes.go` picks the backend's source, and network drives (`src/go/rclone/netdrive/poll.go`) take theirs from it too. A backend whose source fails is listed, unless the network is gone.

| Backend | Cursor | Changes | After a restart |
|---|---|---|---|
| Proton | last event of the volume's event log and the sync folder's link ID, asked through Syncative's Proton backend for rclone (`src/go/proton/rclonefs`) | the changed links with their decrypted names, placed by ID | kept |
| Nextcloud, ownCloud | the sync folder's ETag, which the server renews with every change below it | a walk into the subfolders whose ETag changed (`src/go/rclone/dav/tags.go`) | kept |
| OneDrive | the delta token of the drive's change log and the sync folder's item ID, asked through Syncative's rclone fork (`backend/onedrive/syncative.go`, `src/go/rclone/changes/onedrive.go`) | the changed items with their names, placed by ID: the delta listing gives no paths | kept |
| MEGA | the position (`sn`) of the account's event stream and the sync folder's node handle, asked through Syncative's rclone and go-mega forks (`backend/mega/syncative.go`, `src/go/rclone/changes/mega.go`) | the changed nodes with their names, placed by handle | one full listing: go-mega fetches the whole tree at sign-in and knows only the positions since |
| Filen | the second and UUIDs of the newest events seen in the account's event log and the sync folder's UUID, asked through Syncative's rclone fork (`backend/filen/syncative.go`, `src/go/rclone/changes/filen.go`) | the changed items, looked up as they are now and placed by UUID | kept |
| Koofr, Jottacloud | the connection and the number of changes so far of the account's event stream, which Syncative's rclone fork follows in the background from the first pass on (`backend/koofr/syncative.go`, `backend/jottacloud/syncative.go`, both keeping the log in `lib/eventlog`) | the folders holding the paths it reported | one full listing: the server keeps nothing for a client, so a position names the connection it was taken on |
| Google Drive, Dropbox | the provider's change-log token, asked once per pass through Syncative's rclone fork | the folders holding the paths it reported (`src/go/rclone/changes/changes.go`) | one full listing: rclone names Drive's changes through the folders its backend has listed in this run |
| Other rclone backends | none | | every pass lists |

One answer per remote:

- The sync folders of a remote ask one after the other in a pass and share one answer: an answer up to 3 s old stands in for the request (`AnswerReuse` in `src/go/rclone/call.go`). The window is shorter than the shortest interval (5 s), so every pass asks at least once.
- Proton, OneDrive, MEGA, Filen, Koofr, Jottacloud, Google Drive, Dropbox: the change log covers the whole remote, so a quiet pass makes one request for all folders. A folder whose cursor stayed behind gets the kept answers since its cursor.
- Nextcloud: the server renews the root's ETag with every change below it, also for a change by the owner of a folder shared with the user (tested on Nextcloud 34); ownCloud Classic 10.16 and Infinite Scale 8.2 do the same for changes of the user's own files, Infinite Scale a moment after the change. A pass asks the root's ETag once; a folder whose ETag was read under the root's current ETag skips its own request (`tagGate` in `src/go/rclone/dav/tags.go`). A quiet pass makes one request, a pass with changes one more than without the gate.
- Every ETag request goes through one HTTP client, so its connection stays open between passes.

Google Drive and Dropbox:

- Every sync folder of a remote asks with its own token. The answers stay in memory by the token they start from (the last 64), so all of them hear the same changes: Drive's backend names a renamed or moved folder's old path only once, since the fork then drops that folder from rclone's folder cache, where its old path would otherwise still lead to it.
- The change query uses the backend that rclone's cache holds, the one the listings fill. Two callers can create a remote's backend at the same time; then the later one stays in the cache, and the first pass that sees the switch lists once.
- Drive names a change by the item's ID and its parents' IDs, which rclone's own change handling places through its folder cache only. A file deleted for good (the change has no parents then), a file moved into a folder rclone never listed, and a change to a shortcut's target would go unnamed. The fork's drive backend remembers where listings and the log itself saw files and shortcuts (`backend/drive/syncative.go`) and names those paths too. After a start the sync lists once anyway (`run` in `changes.go`), which fills it. It also asks for changes outside My Drive, where a shortcut may point.

OneDrive:

- An item names its parent by ID, which the sync matches against the IDs the listing recorded (`driveID#itemID`, as rclone's onedrive backend names items). A token too old for the drive (410 Gone, `resyncRequired`) starts the log anew and the pass lists in full.
- A folder shared with the account and added to its OneDrive lives on the owner's drive, whose changes this drive's log doesn't report; the hourly full listing catches them ([todo](../todo.md)).

MEGA:

- go-mega keeps the whole node tree in memory and follows the event stream in the background to keep it current, so neither a listing nor a change query asks the server. The fork's go-mega records which nodes each batch of events changed, only once the batch is applied, so a position never runs ahead of the tree; the last 4096 batches are kept.
- The tree follows the stream only while the stream can be followed. When the server answers that too many events piled up since the position (`-6`, ETOOMANY, e.g. after a long sleep) or an event can't be applied to the tree, the fork's go-mega fetches the whole tree again, as MEGA's own SDK does; every position taken before is then unknown, so the next pass lists, from the fresh tree. An ended session (ESID) stops the tree: listings and change queries fail instead of answering from it.
- A node in the rubbish bin, deleted, or an older version of a file (MEGA keeps versions as children of the file) is reported gone. A replaced file is a new node, so a new version shows as two changes: the new handle and the old one gone.

Filen:

- The event log pages backwards in whole seconds, 100 events at a time, so a position is a second and the UUIDs of the events since it already seen. It reaches back 60 s before the newest event seen (at most 500 events), so an event stored a little late with an earlier second is still found. A log that ends before reaching the position (older events dropped) makes the pass list. Items are looked up eight at a time; a trashed folder, a trashed or replaced file (a new version is a new UUID) and a deleted item are reported gone.

Koofr:

- The stream is the one Koofr's open-source Vault app follows: a WebSocket at `wss://app.koofr.net/events?wsauth=true`, signed in with the same basic-auth header as the HTTP API, registered for the mount's root. Events name paths: created, removed, copied (the new path), moved (both paths); tag updates and sync notices are ignored, and an event that doesn't name what changed (`fileRefreshed`, an unknown type) makes the pass list. The last 4096 changes of a connection are kept.
- A dropped connection (sleep, network loss) is opened again after a pause of 1 s, doubling up to 1 min; the positions of the old connection are unknown, so the next pass lists once.
- Events can arrive a few seconds after the change. A change still on its way when a pass asks comes with the next pass.
- A stream can stay open without reporting what happens. The backend's own changes check it (`Expect` in `lib/eventlog`): uploads, deletes and moves through any backend of the remote are expected as events, registered before the request since the event may come before its answer. One that isn't reported within 1 min drops the connection, and the next pass lists.

Jottacloud:

- The stream is the one Jottacloud's own desktop client follows: a WebSocket at `wss://websocket.jottacloud.com/ws/{user}/{access token}`, with the OAuth access token rclone keeps in the config, then `{"SUBSCRIBE":{"PATH":"ALL",…}}` for the whole account. Events name absolute paths (`/{user}/Jotta/Archive/…`), which the fork maps to the remote's: uploads, deletes, restores and new folders name one path, moves both (`FROM`, `TO`), copies the new one. A change to a folder holding the remote's root, or an event of an unknown type below it, makes the pass list.
- The client sends `{"PING":"Ok"}` every 20 s and the server answers `{"PONG":"ok"}`; a connection without any message for 40 s is opened again. The ping goes out as the exact bytes: the server answered none sent with the trailing newline that `wsjson.Write` adds. Reconnecting works as for Koofr.
- Twice in testing, the next passes didn't get the event of a delete Syncative itself had made; later tries got it every time. The check of the stream by the backend's own changes works as for Koofr. An upload whose content the server already had (it completes the allocation itself) isn't expected, as it may change nothing.

More than 64 folders to fetch, a folder without an ETag, the sync folder itself renamed or gone, or a Proton event that can't be read make the pass list in full.

## Paths and IDs

Proton addresses items by link ID, and rclone by path. Syncative's Proton backend finds a folder's ID through rclone's folder cache, as the drive backend does, and a file's in its folder's listing. The last four listings answer for 30 s, so copying a folder's files lists it once, not once per file; a change by another client clears them.

## Times

Proton lists a file with the time its active revision was uploaded, which never drifts, and keeps the time the file was last modified before the upload in the revision's encrypted extended attributes. The sync compares the listed time (rclone's `ModTime`); downloads and the conflict dialog take the other one, which the Proton backend gives as the metadata `mtime`. Proton downloads copy with rclone's `Metadata` option, so the file gets that time from the copy, and `details` asks for it. When Proton doesn't answer for the attributes, the copy and `details` fail and the next pass tries again: the listed time would give old files today's date and reorder galleries sorted by date (issue 25). A network drive shows that time as well (`ModifiedTime` of the Proton backend, `src/go/rclone/modtime/modtime.go`): the Linux mount through its wrapper's files, Android's documents provider for files the VFS holds as the remote has them; a file written on the drive shows the VFS's own time until it is listed again.

Testing: *Remote change detection* in [testing.md](testing.md).
