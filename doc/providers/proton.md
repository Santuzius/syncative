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

## Sign-in with the password

Behind *Enter the password here instead*. Proton may refuse it although the password is right:

- **Code 9001:** a CAPTCHA. Syncative opens it in the browser, and the next try sends its token.
- **Code 2028**, HTTP 422 at `POST /auth/v4`, with the message "This version of the app is no longer supported, please update to continue using the app". The message is misleading: 2028 is `BANNED` in [Proton's own code](https://github.com/ProtonMail/protoncore_android/blob/main/network/domain/src/main/kotlin/me/proton/core/network/domain/ResponseCodes.kt), its abuse protection, while a version that is too old gets 5003. It can also come after a solved CAPTCHA. Other third-party clients see it too ([proton-drive-linux#39](https://github.com/narrrl/proton-drive-linux/issues/39), [proton-photos#143](https://github.com/gitakoos/proton-photos/pull/143)); for some it ended after a day without tries, for others not. Syncative shows its own message, which points to the browser.

In December 2026 an account whose password sign-in got 2028 could sign in through the browser from the same computer, under Syncative's app version.
