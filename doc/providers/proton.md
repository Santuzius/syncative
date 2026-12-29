# Proton Drive

Proton Drive goes through Syncative's own Go client (`src/go/proton/`), built on go-proton-api and offered to rclone as a backend. Proton's rules for third-party Drive clients are in the [Drive SDK's README](https://github.com/ProtonDriveApps/sdk#usage-guidelines-for-personal-projects).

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
