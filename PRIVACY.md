# Privacy Policy

Last updated: 2026-12-30

Syncative is a file synchronization client for Linux and Android, maintained by Alexander Menzel ([github.com/Santuzius](https://github.com/Santuzius)). This policy describes how Syncative handles your data, including data it accesses through Google APIs.

## Summary

- Syncative runs entirely on your own computer or phone. There is no Syncative server, no account with the developer, no telemetry, no analytics, no crash reporting and no advertising.
- Syncative only talks to the cloud providers and servers you connect, to sync or show the folders you choose.
- The developer never receives, sees or stores any of your files, credentials or usage data.

## Data Syncative accesses

- **Files and folders** in the cloud storage you connect and in the local folders you pair with them, only to keep each pair in sync as you configured it.
- **Android:** "All files access" lets Syncative sync folders anywhere in the phone's shared storage. It reads and writes only the folders you pair.
- **Google Drive:** access to your whole Drive (`https://www.googleapis.com/auth/drive`), because you can pair any folder of it, including files Syncative did not create.
- **Credentials:** depending on the provider, sign-in tokens or your user name and password, a client ID and secret if you enter your own, and for Proton Drive a key passphrase (below).

## How credentials are stored

Credentials never leave your device, except to sign in to the provider they belong to.

Syncative stores the credentials of all providers in the same way. Anyone who can read your unlocked keyring, or who has root access to your phone, can use them to reach your files.

- **Linux:** in your system keyring (e.g. GNOME Keyring or KWallet).
- **Android:** in Syncative's private app storage, encrypted (AES-256-GCM) with a key that the Android Keystore generates and never hands out. Other apps cannot read this storage. Syncative excludes all its data from Android's cloud backup and from the transfer to a new phone.
- **While Syncative runs,** it also uses a file that only Syncative can read, encrypted under a random password stored like the other credentials. On Linux it is a temporary file deleted when you log out; on Android it stays in the private app storage.
- **Proton Drive:** you sign in on Proton's own page in your browser, so Syncative never sees your password. If you enter it in Syncative instead, it is used once and not stored. The key passphrase derived from it is stored, so Syncative can encrypt and decrypt your files. Proton's own apps keep the same kind of key.
- Syncative also keeps a local database of your folder pairs and the names of synced files, to detect changes, and prints file names in its diagnostic output (the system journal on Linux, Android's log on Android). Neither contains passwords, keys or tokens.
- **Network drives** keep copies of recently opened files on your device, so they open faster and work offline. Removing the network drive in Syncative deletes them.
- A settings file exported from Preferences contains your remotes, folders and preferences, but no credentials.

## How data is shared

- Files are transferred only between your computer or phone and the provider you connected, over encrypted connections. The only exception is a server of your own that you enter with an `http://` address.
- Proton Drive is end-to-end encrypted: Syncative encrypts file contents and names before upload, so Proton cannot read them.
- Like any client, Syncative shows the provider your IP address, the files it transfers and an app identification.
- Syncative accesses the providers through the open-source [rclone](https://rclone.org) library, and Proton Drive also through Proton's [go-proton-api](https://github.com/ProtonMail/go-proton-api). Both run inside Syncative and send nothing to their developers. Dropbox and OneDrive may show "rclone" as the app's name when you sign in.
- Syncative does not share, sell or transfer your data to the developer or any third party.
- Your use of each provider is governed by its own privacy policy (e.g. [Google](https://policies.google.com/privacy), [Proton](https://proton.me/legal/privacy), [Dropbox](https://www.dropbox.com/privacy)).

## Google API Services

Syncative's use and transfer of information received from Google APIs adheres to the [Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy), including the Limited Use requirements. Google user data is used solely to provide the sync feature you see in Syncative. It is not used for advertising, not used to train AI or machine-learning models, not read by humans, and not transferred to anyone.

## Deleting your data

- Removing an account in Syncative deletes its credentials and its sync state. For Proton Drive it also ends the session at Proton, if you are online.
- You can also revoke Syncative's access in your account settings at the provider, for Google at [myaccount.google.com/permissions](https://myaccount.google.com/permissions).
- On Linux, remove your network drives in Syncative first, which deletes their cached files. Uninstalling Syncative and deleting its data directory (`~/.local/share/syncative`, or `~/snap/syncative` for the Snap) then removes everything else. On Android, uninstalling the app removes all its data, including the Keystore key. Your synced files stay in place, locally and in the cloud.

## Children

Syncative is not directed at children under 13 and collects no personal information from anyone.

## Changes

Changes to this policy are published in this file; its history is available in the repository.

## Contact

Questions about this policy: open an issue at [github.com/Santuzius/syncative/issues](https://github.com/Santuzius/syncative/issues).
