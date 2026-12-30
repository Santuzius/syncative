# Proton Drive

Proton Drive goes through Syncative's own Go client (`src/go/proton/`), built on go-proton-api and offered to rclone as a backend. Proton's rules for third-party Drive clients are in the [Drive SDK's README](https://github.com/ProtonDriveApps/sdk#usage-guidelines-for-personal-projects).

## App version

Every request names Syncative in `x-pm-appversion` as `external-drive-syncative@<version>-stable`, set in `lib.rs`. Proton forbids posing as one of its own apps, and another project's name is no better: don't change it to get past a refusal.

## Sign-in through the browser

The default. Proton's own Drive CLI signs in the same way, and its code has a client ID for builds that aren't Proton's (`external-drive`). The protocol is in [auth.ts and authWeb.ts](https://github.com/ProtonDriveApps/sdk/tree/main/incubating/account/js/src), Syncative's side in `src/go/proton/extras/browser_sign_in.go` and `src/services/auth/proton.rs`:

1. `GET /auth/v4/sessions/forks`, without a session, returns a `Selector` and a `UserCode`.
2. Syncative makes a random key and opens `https://account.proton.me/desktop/login?app=drive&pv=3#payload=0:<UserCode>:<key>:external-drive`. The user signs in there; password, 2FA code and CAPTCHA stay between them and Proton.
3. Every 5 s, for at most 10 minutes, Syncative asks `GET /auth/v4/sessions/forks/<Selector>`. Until the user has finished, Proton answers 422 with code 2001 "Invalid selector".
4. The answer holds a session of its own (`UID`, access and refresh token) and the salted key password, encrypted with the key from step 2. That is all a saved session consists of, so from here on it is a normal `drive.Resume`.

A session that can't be used, or that arrives after the user cancelled, is signed out again, so it doesn't stay in the account's list of sessions.

## The saved session

A session is `uid`, `access_token`, `refresh_token` and `salted_key_pass`. It is kept as JSON in the option `session` of the remote's section in the rclone config, like the `token` of rclone's OAuth backends, so on the Rust side Proton is a remote like the others.

- **Resuming:** the backend resumes it on first use (`src/go/proton/rclonefs/sessions.go`) and tries again at most every 30 s while that fails. All backends of a remote, one per folder and network drive, share the one session: a refresh token works only once, so a second session on the same credential would sign the first one out.
- **Renewed tokens** go into the config at once. Rclone writes its config file then, and `SyncativeNextConfigSave` wakes a thread in Rust (`watch_config` in `src/infrastructure/rclone/client.rs`) that copies the file to the keyring, for every provider.
- **Signing in again** (`src/services/auth/proton.rs`) puts the new session into the config, unmounts the remote's network drives, which still use the backend made for the old one (one with an open file follows once it is closed), and only then ends the old session at Proton. Removing the remote ends its session too.
- **Versions up to 0.31.0** kept one keyring entry per remote, `proton-session-<name>`. `src/infrastructure/persistence/migrations/proton_session_to_config.rs` moves them at the first start. There is no way back: an older version can't use a moved session, and the remote has to be added again there.

## Sign-in with the password

Behind *Enter the password here instead*. Proton may refuse it although the password is right:

- **Code 9001:** a CAPTCHA. Syncative opens it in the browser, and the next try sends its token.
- **Code 2028**, HTTP 422 at `POST /auth/v4`, with the message "This version of the app is no longer supported, please update to continue using the app". The message is misleading: 2028 is `BANNED` in [Proton's own code](https://github.com/ProtonMail/protoncore_android/blob/main/network/domain/src/main/kotlin/me/proton/core/network/domain/ResponseCodes.kt), its abuse protection, while a version that is too old gets 5003. It can also come after a solved CAPTCHA. Other third-party clients see it too ([proton-drive-linux#39](https://github.com/narrrl/proton-drive-linux/issues/39), [proton-photos#143](https://github.com/gitakoos/proton-photos/pull/143)); for some it ended after a day without tries, for others not. Syncative shows its own message, which points to the browser.

In December 2026 an account whose password sign-in got 2028 could sign in through the browser from the same computer, under Syncative's app version.

## Who signed what

Every name, node key and revision is signed, and the API names the signer: `NameSignatureEmail` and `SignatureEmail` on a link, `SignatureEmail` on a revision and a block. It isn't always the address that owns the drive. It can also be another address of the account, someone the folder is shared with, or nobody (an empty field) for an upload through a public link. Upstream's `Link` drops both fields, so links are read as `extras.Link`.

`src/go/proton/drive/signers.go` picks the keys, following [Proton's SDK](https://github.com/ProtonDriveApps/sdk/blob/main/client/js/src/internal/nodes/cryptoService.ts):

- **An address of the account:** the keys of any of its addresses.
- **Another account:** its public keys from `GET /core/v4/keys/all`, kept for an hour. 33102 and 33103 mean that Proton has none.
- **Nobody:** the key of the folder for a name and a node key, the file's own key for its content.

What happens when the signer can't be checked, e.g. as their account is gone:

- **A name** is used all the same and noted in the log, as Proton's apps do. An error would fail the listing of its whole folder, and an item left out of a listing looks like a deletion to the sync.
- **A node key or content** is refused. Whoever made a node key can read what is uploaded with it, and content ends up on the disk. For node keys this is stricter than Proton's SDK on purpose, which uses them and only marks their author as unverified. A folder made by a deleted account therefore still fails, with "can't verify who made a file's or folder's key".

Before that, only the keys of the drive's own address counted, and one item signed with another key failed its folder with "Signature Verification Error: No matching signature". gopenpgp says that only for a signature inside an encrypted message, which here means a name; a detached one, as on a node key, gives "Invalid signature".

## Listing a folder

`ListChildren` in `src/go/proton/extras/links.go` asks for `GET /drive/shares/<share>/folders/<link>/children`.

- **Sizes and times** are in each file's extended attributes, which the listing gives as `XAttr` on the link itself. The single-revision request gives the same text in the revision. Up to 0.31.0 Syncative looked for it in the listing's `ActiveRevision`, never found it and sent a request per file.
- **The last page:** a page with fewer than 50 links ends the listing, without asking for another one. Proton's web client asks for pages of 50 and ends the same way. Syncative asks for 150, but doesn't take a page of 50 to 149 as the last: if Proton ever lowered its limit, the rest of the folder would look deleted to the sync.

## Two formats for file contents

A file keeps the session key it was made with, and every later version of it has to be encrypted with that key. There are two kinds:

- **Old:** a v3 key packet and v1 data packets. Files made by Syncative and by Proton's older apps.
- **New:** a v6 key packet and v2 data packets with AES-256-GCM, in chunks of 128 KiB. Files made by Proton's newer apps, which use [Proton's SDK](https://github.com/ProtonDriveApps/sdk/blob/main/client/cs/src/Proton.Drive.Sdk/Cryptography/Implementation/RevisionCryptography.cs).

gopenpgp v2 reads both but writes only the old one: with a new key it fails with "error in mdc serialization: bad key length" ([#42](https://github.com/Santuzius/syncative/issues/42)). `encryptBlock` in `src/go/proton/drive/crypto.go` therefore writes the new one through go-crypto.

- **Only the blocks** use the new format. Names, passphrases, extended attributes and block signatures stay in the old one, as in Proton's SDK.
- **New files** still get an old key. rclone 1.75.0 made its new files with v6 node keys, and Proton's web app [couldn't read them](https://github.com/rclone/rclone/commit/d9aa90335). Proton's own files have a v4 node key.
