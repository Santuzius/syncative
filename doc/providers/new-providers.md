# ownCloud, Filen, Koofr, Jottacloud: research notes and plan

Research from November 2026 for four beta providers. Each must detect remote changes without listing the remote and compare files by hash. They are implemented and tested one after another, in the order below; each gets its own progress section here once work on it starts.

## Overview

| | rclone backend | Change source | Hash in rclone | After a restart |
|---|---|---|---|---|
| ownCloud | `webdav`, vendor `owncloud` (Classic) or `infinitescale` (oCIS) | folder ETags, renewed up to the root with every change below, as with Nextcloud | Classic: SHA-1 and MD5; Infinite Scale: SHA-1 | kept |
| Filen | `filen` | the account's persistent event log, `POST /v3/user/events` | BLAKE3 (rclone's Go SDK); Filen's own apps write SHA-512 | kept |
| Koofr | `koofr` | live WebSocket event stream, `wss://app.koofr.net/events?wsauth=true` | MD5 | one full listing |
| Jottacloud | `jottacloud` | live WebSocket event stream, `wss://websocket.jottacloud.com/ws/{user}/{access token}` | MD5 | one full listing |

None of the four backends implements `ChangeNotify` in rclone (checked in the rclone fork, branch `syncative`, November 2026).

## ownCloud

- Both server products are supported ("Both" decided by the user): ownCloud Classic (OC10, PHP) and ownCloud Infinite Scale (oCIS, Go). Testing with Docker containers of both.
- rclone's webdav backend (`backend/webdav/webdav.go`): vendor `owncloud` sets `hasOCMD5` and `hasOCSHA1`, vendor `infinitescale` only `hasOCSHA1`; checksums come from the `oc:checksums` property.
- Change detection: reuse the Nextcloud ETag gate (`src/go/rclone/dav/tags.go`, formerly package `nextcloud`), which accepted only vendor `nextcloud`. The trash code in `src/go/rclone/dav/trash.go` stays Nextcloud-specific.
- On the Rust side, `ProviderKind` is found from the rclone type alone (`from_rclone_type`, `fill_provider_kinds` in `src/domain/ports.rs`); ownCloud shares type `webdav` with Nextcloud, so the vendor has to be read too.
- oCIS sign-in for third-party clients goes through OpenID Connect or, with basic auth over WebDAV, app tokens ([auth-app service](https://doc.owncloud.com/ocis/8.2/admin/deployment/services/s-list/auth-app.html), enabled by the admin) or the password (only with `PROXY_ENABLE_BASIC_AUTH`). The product is told from `status.php`.

### ownCloud: progress (done)

- **Change detection:** the folder-ETag gate, now package `dav` (`src/go/rclone/dav/tags.go`), accepts the vendors `nextcloud`, `owncloud` and `infinitescale`; the trash-bin restore of network drives stays Nextcloud-only (`dav.HasTrash`). Both ownCloud products renew a folder's ETag up to the root with every change below it (checked on ownCloud 10.16.8 and Infinite Scale 8.2.4; Infinite Scale asynchronously, a moment after the change).
- **Hashes:** both servers report SHA-1 and MD5 in `oc:checksums`, also for files uploaded by other clients; rclone reads SHA-1 for both vendors, which Syncative compares.
- **Sign-in:** *Add remote* offers ownCloud (beta) with URL, username and password or app token. `syncative/server-product` (`src/go/rclone/dav/product.go`) reads `status.php` and picks the vendor: Infinite Scale reports a `productversion`, Nextcloud the product name `Nextcloud`, anything else counts as Classic. A server of the other product is refused with a hint to choose it. `ProviderKind::OwnCloud` is found from type `webdav` plus the vendor (`ProviderKind::from_rclone_config`).
- **Tested:** the remote checklist steps 1–7 on the desktop test instance against both containers (changes by another client through WebDAV, renames, moves within and between sync folders and out and back in, trash and restore, time-only changes, the sync folder's own rename and trash, a restart with changes made while stopped: all applied without listing). On the Pixel 4a against Classic: sign-in, a folder shared with the desktop, changes in both directions applied without listing. Not tested: removing the remote, network loss (generic code paths).

## Filen

- rclone's backend needs `email`, `password` and an `api_key` (normally from the Filen CLI's `export-api-key`). The Go SDK's `filen.New(ctx, email, password, twoFactorCode)` (`filen-sdk-go` v0.0.39) logs in and yields the key, so Syncative can ask for e-mail, password and 2FA code itself.
- **Change log:** `POST /v3/user/events` with `{filter, timestamp}` (`filen-sdk-ts`, `src/api/v3/user/events.ts`) returns account events with `id`, `timestamp`, `uuid` and a `type`: among others `fileUploaded`, `fileVersioned`, `fileRestored`, `versionedFileRestored`, `fileMoved`, `fileRenamed`, `fileMetadataChanged`, `fileTrash`, `fileRm`, `folderTrash`, `folderMoved`, `folderRenamed`, `folderMetadataChanged`, `subFolderCreated`, `baseFolderCreated`, `folderRestored`, `deleteFolderPermanently`, `deleteFilePermanently`, `trashEmptied`. Events carry the item's encrypted metadata but no parent. Whether `timestamp` pages backwards (older than) is to be checked live.
- To place a changed item: `POST /v3/file` and `POST /v3/dir` (`src/api/v3/file/get.ts`, `dir/get.ts`) return `parent` and `trash`; a permanently deleted item gives an error. So the plan is an item log by UUID (rclone's Filen `Object.ID()` is the UUID), like OneDrive and MEGA.
- A live socket.io stream also exists (`src/socket/index.ts`: `fileNew`, `fileMove`, `fileTrash`, `folderSubCreated`, …), but it isn't persistent.
- **Hashes:** the TypeScript SDK (web, desktop, mobile apps) writes SHA-512 into the metadata field `hash` (`src/cloud/index.ts`); the Go SDK reads and writes only `blake3` (`filen/types/shared_types.go`). Files from Filen's apps therefore have no hash in rclone. Plan: the fork reports both, `sha512` and `blake3`, and writes both on upload; Syncative compares whichever the file has (new `HashKind`s; `blake3` crate 1.8.7 and `sha2` are available).
- Times: millisecond precision, `SetModTime` supported (`UpdateMeta`).

### Filen: progress (done)

- **Account:** Filen no longer has a free plan (November 2026); an account without a plan has 0 bytes of storage and every upload fails with "Maximum storage reached". The test account has a paid plan.
- **Event log, checked live:** `POST /v3/user/events` with `{"filter":"all","timestamp":T}` returns the 100 newest events older than Unix second `T`, newest first. Event `id`s are not in time order; each event has its own `uuid`, and file and folder events name their item in `info.uuid` (with `info.parent` on many), fields the TypeScript SDK's types leave out. No event showed up later with an older timestamp.
- **Change detection:** an item log by UUID, like OneDrive and MEGA (`backend/filen/syncative.go` in the rclone fork, `src/go/rclone/changes/filen.go`). The position is the second of the newest event seen plus the UUIDs of that second's events already seen. Each changed item is looked up as it is now with `/v3/file` and `/v3/dir` (parent, encrypted name, `trash`, `versioned`); trashed, deleted and replaced items count as gone. More than 5000 events since the position, a second with more than 100 events, or a `deleteAll` event make the pass list.
- **Hashes:** the fork's copy of the Go SDK (`filen-sdk-go`, branch `syncative`) reads and writes SHA-512 in the metadata field `hash` next to `blake3`; rclone's backend reports both. Syncative compares BLAKE3 and falls back to SHA-512 per file (`HashKind::fallback`), so files from Filen's own apps compare too.
- **Sign-in:** *Add remote* offers Filen (beta) with e-mail, password and an optional 2FA code (`src/services/auth/filen.rs`). The config is created with the backend's `login` state (upstream rclone, cherry-picked into the fork), which signs in and saves the API key.
- **Tested:** the remote checklist steps 1–7 on the desktop test instance, with the Pixel 4a and the probe tests (see [testing](../development/testing.md)) as the second client: all changes applied without listing; a folder uploaded by the web app (SHA-512 only) was taken as synced by hash without a transfer. Not tested: removing the remote, network loss (generic code paths).

## Koofr

- rclone's backend: basic auth with e-mail and an app password, `Hashes()` MD5. `SetModTime` returns `ErrorCantSetModTimeWithoutDelete`; with `setmtime` the upload keeps the mtime (`Precision` 1 ms), so a time-only change needs a re-upload.
- **Change stream:** Koofr's own open-source Vault app (`koofr/vault`, `vault-core/src/eventstream/`) opens `wss://<base>/events?wsauth=true`, sends `{"action":"auth","authorization":"…"}`, then `{"action":"register","mountId":…,"path":…}` per watched path and receives `{"action":"event","listenerId":…,"event":{…}}`. Event types: `fileCreated`, `fileRemoved`, `fileCopied` (`path`, `newPath`), `fileMoved` (`path`, `newPath`), `fileTagsUpdated`, `fileRefreshed` (something changed below `path`), `fileSyncDone`; created/removed events carry the file with `name`, `type`, `modified`, `size`, `hash`. Clients `ping` to keep the connection open.
- No REST "changes since" endpoint was found (Vault's API calls, the go-koofrclient methods).
- Plan: the fork follows the stream in the background and keeps an in-memory log of changed folder paths with a per-session position, like go-mega's change log; a dropped connection makes older positions unknown, so the next pass lists.

### Koofr: progress (done)

- **Event stream, checked live:** the `auth` message accepts the basic-auth header rclone sends (`Basic base64(e-mail:app password)`); no token is needed. A registration for the root reports changes anywhere below it, with paths relative to the registered path. New, overwritten, trashed, restored and moved files and folders, and a re-upload of the same content, all came as events naming their paths: none made a pass list (no `fileRefreshed` or unknown type). Events can come a few seconds after the change.
- **Change detection:** `backend/koofr/syncative.go` in the rclone fork follows the stream from the first `ChangesStartToken` on (coder/websocket over rclone's HTTP client) and answers `ChangesSince` from the changes of the current connection; Syncative uses it through the PathLog source like Google Drive.
- **Hashes:** MD5 (`HashKind::Md5`, `md-5` crate).
- **Trash:** files only; a trashed folder shows as its files, and restoring a file brings its folders back. `GET /api/v2.1/trash` lists it, `POST /api/v2.1/trash/undelete` with `{"files":[{"mountId","path"}]}` restores, both with the same basic auth.
- **Sign-in:** *Add remote* offers Koofr (beta) with e-mail and an app password, and a button opening the page that makes one (`src/services/auth/koofr.rs`).
- **Tested:** the remote checklist steps 1–7 on the desktop test instance, with rclone and the trash API as the other client and the Pixel 4a syncing one folder: all changes applied without listing, except one listing after a restart and after the stream dropped. Not tested: removing the remote, network loss (generic code paths).

## Jottacloud

- rclone's backend: sign-in with a personal login token from the web interface (config state `standard` → `standard_token`, then `choose_device`; default device `Jotta`, mountpoint `Archive`), OAuth tokens kept in the config. `Hashes()` MD5, `Precision` 1 s, `SetModTime` supported.
- **Change stream:** documented by the open-source crate `akeamc/jotta` (`jotta/src/events.rs`, after ttyridal's "Jotta protocol" wiki): a token from `GET https://jfs.jottacloud.com/rest/token/{user}/createToken`, then `wss://websocket.jottacloud.com/ws/{user}/{token}`, `{"SUBSCRIBE":{"PATH":"ALL","UA":…}}` and `PING`. Server events (`ST` with data `D`): `NEW_UPLOAD`, `DELETE`, `RESTORE`, `MOVE` (with `FROM`, `TO` paths like `/{user}/Jotta/Sync/…`, `md5`, `size`, `modified`), `CREATE_DIR`, `HARD_DELETE_DIR`. Whether it still works in 2026 is to be checked live.
- Plan: like Koofr; event paths are mapped from `/{user}/{device}/{mountpoint}/…` to the remote's paths.

### Jottacloud: progress (done)

- **Event stream, checked live:** the createToken token is refused (`{"error":"401 - Unauthorized"}`). Jottacloud's own CLI daemon (`jottad`, package `jnote`, found in its binary) connects to `wss://websocket.jottacloud.com/ws/{user}/{OAuth access token}`, and so does the fork, with the access token rclone keeps. `SUBSCRIBE` is answered with `{"SUBSCRIBE":{"PATH":"ALL","LAST_UUID":…}}`, `{"PING":"Ok"}` with `{"PONG":"ok"}`; a ping sent with a trailing newline gets no answer. Event types seen: `NEW_UPLOAD`, `CREATE_DIR`, `DELETE`, `DELETE_DIR`, `MOVE_FILE`, `MOVE_DIR`, `COPY`; paths are absolute, `/{user}/Jotta/Archive/…`.
- **Change detection:** `backend/jottacloud/syncative.go` in the rclone fork follows the stream like Koofr's backend; both keep the connection's log in the fork's `lib/eventlog`. Syncative uses it through the PathLog source.
- **Hashes:** MD5, as for Koofr.
- **Tokens:** every refresh gives a new refresh token, which rclone writes only into the runtime config file. Syncative used to start from the keyring's copy, the token from sign-in, after a restart. In testing (November 2026) that token was accepted at two refreshes 50 min apart; the refresh token issued at the first was then refused, and after that the sign-in's token too, so the whole sign-in ended. The phone's sign-in had ended before, also with `invalid_grant`. The rclone client now copies the config file to the keyring whenever it changes (checked after every sync pass and on quit, `store_watched_config` in `src/infrastructure/rclone/client.rs`), so a restart goes on with the newest token. No second client (such as rclone with a copy of the config) may refresh with the same sign-in.
- **Sign-in:** *Add remote* offers Jottacloud (beta) with a personal login token, and a button opening the page that makes one (`src/services/auth/jottacloud.rs`). The config is created with the backend's `standard_token` state; device and mountpoint stay at their defaults (`Jotta`/`Archive`, the web app's *Archive* section).
- **Tested:** the remote checklist steps 1–7 on the desktop test instance, with rclone and the web app (restores) as the other client, and the Pixel 4a syncing one folder with changes in both directions: all changes applied without listing, except one listing after each restart. Not tested: removing the remote, network loss (generic code paths).

## Common for Koofr and Jottacloud

- Path-based changes fit the existing PathLog source (`ChangesStartToken`, `ChangesSince` in `src/go/rclone/changes/changes.go`, used for Google Drive and Dropbox); the cursor's per-run prefix already makes the first pass after a restart list.
- The rclone fork has a WebSocket library since Koofr: `github.com/coder/websocket`.

## Test accounts

Throwaway accounts for Filen, Koofr and Jottacloud are available; the user signs in on the desktop test instance and the Pixel 4a when asked. ownCloud runs in Docker.
