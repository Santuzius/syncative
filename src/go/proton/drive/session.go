package drive

// Session lifecycle for the native Proton Drive client: the login flow (username + password [+ TOTP]), the keyring unlock, and resuming from a saved credential. Ported and trimmed from Proton-API-Bridge/common/user.go + keyring.go.
//
// Storing the credential is the caller's: Resume hands it every renewed one. The Drive operations (list, upload, download, trash) attach to the Session type.

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"sync"

	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// ResetConnections closes every connection to Proton, so that requests cut off by a network change fail at once and their retries dial over the new network.
func ResetConnections() {
	logf("drive: network changed; closed %d connection(s) to Proton.", extras.CloseConnections())
}

// AppVersion is sent as `x-pm-appversion` on every Proton API call. Proton's guidelines for third-party Drive clients ask for `external-drive-{name}@{semver}-{channel}`; Syncative sets its real version through SetAppVersion at startup, before any session exists.
var AppVersion = "external-drive-syncative@0.0.0-dev"

// SetAppVersion replaces AppVersion. Call it before the first Login or Resume.
func SetAppVersion(v string) {
	if v != "" {
		AppVersion = v
	}
}

// Errors that can surface through the FFI boundary. Message text is
// the only thing the Rust side sees — keep them short and actionable.
var (
	ErrUsernamePasswordRequired = errors.New("username and password are required")
	ErrMailboxPasswordRequired  = errors.New("this account uses two-password mode; a mailbox password is required")
	ErrTwoFARequired            = errors.New("this account requires a 2FA code")
	ErrFailedToUnlockUserKeys   = errors.New("failed to unlock user keys with the provided password")
	ErrInvalidCredential        = errors.New("the saved Proton session is missing or malformed")
	// Shown instead of Proton's message, which asks to update the app (see extras.CodeBanned).
	ErrPasswordSignInBlocked = errors.New("Proton blocks signing in with the password from here (Code 2028). Updating Syncative doesn't help; sign in through the browser instead")
)

// Session owns everything we need to make authenticated calls to
// Proton Drive. The Manager holds the HTTP client + rate limit state;
// the Client holds the authenticated session. Keyrings are unlocked
// and cached in memory.
type Session struct {
	m *proton.Manager
	c *proton.Client

	// The reusable credential. AccessToken and RefreshToken change underneath us: on a 401 the upstream client refreshes, and Proton hands back a new refresh token that works once. The AuthHandler registered in Login and Resume writes the new pair here and passes it to onRenewal. Guarded by authMu, because refreshes fire from arbitrary API calls while protonextAuth and AsCredential read the same fields.
	authMu        sync.RWMutex
	UID           string
	AccessToken   string
	RefreshToken  string
	SaltedKeyPass string // base64(saltedKeyPass bytes)
	// onRenewal stores a renewed credential; nil when nobody keeps it.
	onRenewal func(ReusableCredential)

	// In-memory unlocked keyrings. Cleared on Close().
	userKR  *crypto.KeyRing
	addrKRs map[string]*crypto.KeyRing
	addrs   map[string]proton.Address
	// ownKeys are the public keys of all the account's addresses, for signature checks (see signers.go).
	ownKeys *crypto.KeyRing

	// Drive state populated by bootstrapDrive (see drive.go). All
	// later Drive operations read these fields; they're nil only
	// between Login()/Resume() and the bootstrap's completion.
	mainShare        *proton.Share
	mainShareKR      *crypto.KeyRing
	defaultAddrKR    *crypto.KeyRing
	rootLink         *extras.Link
	signatureAddress string
	volumeID         string

	// Caches — link metadata and decrypted keyrings. Populated
	// lazily by getLink / linkKR / ListDirectory. Avoids redundant
	// API round-trips during recursive listings where each folder
	// requires walking the parent keyring chain. Guarded by cacheMu:
	// rclone calls the backend from several goroutines at once.
	cacheMu   sync.Mutex
	linkCache map[string]extras.Link
	krCache   map[string]*crypto.KeyRing
	// signerCache holds other accounts' public keys by address; unverifiedNames the signers noteUnverifiedName has logged.
	signerCache     map[string]signerKeys
	unverifiedNames map[string]struct{}
	// attrCache holds the decrypted extended attributes of file revisions by revision ID.
	attrCache map[string]*FileAttrs

	// Set of ghost link IDs we've already warned about this session.
	// Trashed / deleted links that block an upload can't be removed
	// via the folder's delete_multiple endpoint, so the upload fails
	// every sync cycle until the user empties their Proton trash.
	// Dedupe the warning so the log stays readable.
	warnedGhosts map[string]struct{}

	// hostURL is the API server for the calls through extras; "" for Proton's, tests set their own.
	hostURL string
}

// RootLinkID returns the main share's root folder ID. Callers use this
// as the starting point for directory listings.
func (s *Session) RootLinkID() string {
	if s.rootLink == nil {
		return ""
	}
	return s.rootLink.LinkID
}

// LoginParams is the input to [Login] / FFI entry point.
type LoginParams struct {
	Username        string `json:"username"`
	Password        string `json:"password"`
	MailboxPassword string `json:"mailbox_password,omitempty"`
	TwoFA           string `json:"two_fa,omitempty"`
	// Human-verification challenge from a previous attempt that the
	// user has since solved in the browser (see ErrHumanVerification).
	HVToken   string   `json:"hv_token,omitempty"`
	HVMethods []string `json:"hv_methods,omitempty"`
}

// HVErrorPrefix starts the error message of a login that Proton
// answered with a human-verification request (Code 9001). The JSON
// after the prefix is the challenge (`{"token": …, "methods": […]}`):
// the user solves it at verify.proton.me, then the login is retried
// with the same token — the flow Proton Bridge uses.
const HVErrorPrefix = "HUMAN_VERIFICATION_REQUIRED "

func loginError(err error) error {
	var apiErr *proton.APIError
	if !errors.As(err, &apiErr) {
		return err
	}
	if apiErr.Code == extras.CodeBanned && apiErr.Status == http.StatusUnprocessableEntity {
		return ErrPasswordSignInBlocked
	}
	if !apiErr.IsHVError() {
		return err
	}
	details, detailsErr := apiErr.GetHVDetails()
	if detailsErr != nil || details.Token == "" {
		return err
	}
	b, _ := json.Marshal(map[string]interface{}{"token": details.Token, "methods": details.Methods})
	return errors.New(HVErrorPrefix + string(b))
}

// Login performs a fresh username+password (+ optional TOTP / mailbox
// password) authentication and decrypts the user / address keyrings.
// The caller keeps the session's AsCredential to Resume it later.
func Login(ctx context.Context, p LoginParams) (*Session, error) {
	if p.Username == "" || p.Password == "" {
		return nil, ErrUsernamePasswordRequired
	}
	m := proton.New(
		proton.WithAppVersion(AppVersion),
		proton.WithTransport(extras.NewTransport()),
	)
	var hv *proton.APIHVDetails
	if p.HVToken != "" {
		hv = &proton.APIHVDetails{Token: p.HVToken, Methods: p.HVMethods}
	}
	c, auth, err := m.NewClientWithLoginWithHVToken(ctx, p.Username, []byte(p.Password), hv)
	if err != nil {
		m.Close()
		return nil, loginError(err)
	}
	if auth.TwoFA.Enabled&proton.HasTOTP != 0 {
		if p.TwoFA == "" {
			c.Close()
			m.Close()
			return nil, ErrTwoFARequired
		}
		if err := c.Auth2FA(ctx, proton.Auth2FAReq{TwoFactorCode: p.TwoFA}); err != nil {
			c.Close()
			m.Close()
			return nil, err
		}
	}

	var keyPass []byte
	if auth.PasswordMode == proton.TwoPasswordMode {
		if p.MailboxPassword == "" {
			c.Close()
			m.Close()
			return nil, ErrMailboxPasswordRequired
		}
		keyPass = []byte(p.MailboxPassword)
	} else {
		keyPass = []byte(p.Password)
	}

	userKR, addrKRs, addrs, saltedKeyPass, err := unlockAccount(ctx, c, keyPass, nil)
	if err != nil {
		c.Close()
		m.Close()
		return nil, err
	}

	sess := &Session{
		m:             m,
		c:             c,
		UID:           auth.UID,
		AccessToken:   auth.AccessToken,
		RefreshToken:  auth.RefreshToken,
		SaltedKeyPass: base64.StdEncoding.EncodeToString(saltedKeyPass),
		userKR:        userKR,
		addrKRs:       addrKRs,
		addrs:         addrs,
		linkCache:     make(map[string]extras.Link),
		krCache:       make(map[string]*crypto.KeyRing),
		attrCache:     make(map[string]*FileAttrs),
		warnedGhosts:  make(map[string]struct{}),
	}
	sess.registerAuthHandler()
	if err := sess.bootstrapDrive(ctx); err != nil {
		sess.Close()
		return nil, err
	}
	return sess, nil
}

// Resume rebuilds a Session from a saved credential, without the password. onRenewal gets the credential each time its tokens were renewed, by whatever call, already during Resume. Proton's refresh tokens work only once, so it has to store it at once: a renewed pair that is only in memory when the process ends forces a new sign-in. For the same reason only one session may use a credential at a time.
func Resume(ctx context.Context, cred ReusableCredential, onRenewal func(ReusableCredential)) (*Session, error) {
	saltedKeyPass, err := base64.StdEncoding.DecodeString(cred.SaltedKeyPass)
	if err != nil {
		return nil, err
	}
	m := proton.New(
		proton.WithAppVersion(AppVersion),
		proton.WithTransport(extras.NewTransport()),
	)
	c := m.NewClient(cred.UID, cred.AccessToken, cred.RefreshToken)
	sess := &Session{
		m:             m,
		c:             c,
		UID:           cred.UID,
		AccessToken:   cred.AccessToken,
		RefreshToken:  cred.RefreshToken,
		SaltedKeyPass: cred.SaltedKeyPass,
		onRenewal:     onRenewal,
		linkCache:     make(map[string]extras.Link),
		krCache:       make(map[string]*crypto.KeyRing),
		attrCache:     make(map[string]*FileAttrs),
		warnedGhosts:  make(map[string]struct{}),
	}
	// Attach the refresh callback before the first API call. On resume
	// the stored access token is frequently already expired, so
	// unlockAccount's GetUser triggers an immediate refresh — and that
	// rotation is exactly the one we must capture. Registering it after
	// unlockAccount would drop the newly-issued refresh token and
	// re-invalidate the persisted blob on the very first resume.
	sess.registerAuthHandler()

	userKR, addrKRs, addrs, _, err := unlockAccount(ctx, c, nil, saltedKeyPass)
	if err != nil {
		sess.Close()
		return nil, err
	}
	sess.userKR = userKR
	sess.addrKRs = addrKRs
	sess.addrs = addrs

	if err := sess.bootstrapDrive(ctx); err != nil {
		sess.Close()
		return nil, err
	}
	return sess, nil
}

// unlockAccount mirrors Bridge's getAccountKRs: fetches user +
// addresses, derives saltedKeyPass from keyPass when needed, and
// unlocks the full keyring set. Exactly one of keyPass /
// saltedKeyPass must be non-nil.
func unlockAccount(
	ctx context.Context,
	c *proton.Client,
	keyPass, saltedKeyPass []byte,
) (*crypto.KeyRing, map[string]*crypto.KeyRing, map[string]proton.Address, []byte, error) {
	user, err := c.GetUser(ctx)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	addrsArr, err := c.GetAddresses(ctx)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	if saltedKeyPass == nil {
		if keyPass == nil {
			return nil, nil, nil, nil, errors.New("either keyPass or saltedKeyPass must be set")
		}
		salts, err := c.GetSalts(ctx)
		if err != nil {
			return nil, nil, nil, nil, err
		}
		saltedKeyPass, err = salts.SaltForKey(keyPass, user.Keys.Primary().ID)
		if err != nil {
			return nil, nil, nil, nil, err
		}
	}
	userKR, addrKRs, err := proton.Unlock(user, addrsArr, saltedKeyPass, nil)
	if err != nil {
		return nil, nil, nil, nil, err
	}
	if userKR.CountDecryptionEntities() == 0 {
		return nil, nil, nil, nil, ErrFailedToUnlockUserKeys
	}
	addrs := make(map[string]proton.Address, len(addrsArr))
	for _, a := range addrsArr {
		addrs[a.Email] = a
	}
	return userKR, addrKRs, addrs, saltedKeyPass, nil
}

// ReusableCredential is what a saved session consists of, kept as JSON: enough to Resume it without asking the user. Who has it can read the account's files.
type ReusableCredential struct {
	UID           string `json:"uid"`
	AccessToken   string `json:"access_token"`
	RefreshToken  string `json:"refresh_token"`
	SaltedKeyPass string `json:"salted_key_pass"`
}

// ParseCredential reads a credential from its JSON.
func ParseCredential(text string) (ReusableCredential, error) {
	var cred ReusableCredential
	if err := json.Unmarshal([]byte(text), &cred); err != nil {
		// Without the JSON error, which can quote the text.
		return ReusableCredential{}, ErrInvalidCredential
	}
	if cred.UID == "" || cred.AccessToken == "" || cred.RefreshToken == "" || cred.SaltedKeyPass == "" {
		return ReusableCredential{}, ErrInvalidCredential
	}
	return cred, nil
}

// ResumeFile resumes the session whose credential file `path` holds, and writes renewed ones back to it; for command-line tools.
func ResumeFile(ctx context.Context, path string) (*Session, error) {
	text, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	cred, err := ParseCredential(string(text))
	if err != nil {
		return nil, err
	}
	return Resume(ctx, cred, func(cred ReusableCredential) {
		text, err := json.Marshal(cred)
		if err == nil {
			err = os.WriteFile(path, text, 0600)
		}
		if err != nil {
			logf("drive: couldn't save the renewed session: %v", err)
		}
	})
}

// Revoke ends the session of `cred` on Proton's side, so its tokens stop working. No Session may use the credential any more.
func Revoke(ctx context.Context, cred ReusableCredential) error {
	m := proton.New(
		proton.WithAppVersion(AppVersion),
		proton.WithTransport(extras.NewTransport()),
	)
	defer m.Close()
	c := m.NewClient(cred.UID, cred.AccessToken, cred.RefreshToken)
	defer c.Close()
	return c.AuthDelete(ctx)
}

// AsCredential returns the persistable subset of the session. Read
// under authMu so a rotation in flight can't tear the token pair.
func (s *Session) AsCredential() ReusableCredential {
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	return ReusableCredential{
		UID:           s.UID,
		AccessToken:   s.AccessToken,
		RefreshToken:  s.RefreshToken,
		SaltedKeyPass: s.SaltedKeyPass,
	}
}

// protonextAuth bundles the credential headers protonext needs to make
// HTTP calls against the Proton API. Read under authMu so a concurrent
// AuthHandler-driven token rotation is picked up cleanly by the next
// request rather than racing the field write.
//
// Its Renew handles an expired access token: the extras package has no refresh of its own, and a 401 that reached the caller would read as a dead session and ask for a new sign-in, although the refresh token still works (the change check that starts every pass met this first after a quiet night).
func (s *Session) protonextAuth() extras.Auth {
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	return extras.Auth{
		UID:         s.UID,
		AccessToken: s.AccessToken,
		AppVersion:  AppVersion,
		HostURL:     s.hostURL,
		Renew:       s.renewAuth,
	}
}

// renewAuth renews an expired access token through upstream's client, which refreshes on a 401 and hands the new pair to the AuthHandler (so it gets stored), and returns the extras credentials as they are then. A token that upstream had renewed already is simply picked up.
func (s *Session) renewAuth(ctx context.Context) (extras.Auth, error) {
	if _, err := s.c.GetUser(ctx); err != nil {
		return extras.Auth{}, err
	}
	auth := s.protonextAuth()
	auth.Renew = nil
	return auth, nil
}

// registerAuthHandler mirrors tokens the upstream client renewed onto the Session and hands them to onRenewal. The upstream client renews its own copy only; without this the stored credential keeps the original refresh token, which Proton invalidates on first use. Called once from Login and Resume, before any Drive API traffic.
func (s *Session) registerAuthHandler() {
	s.c.AddAuthHandler(func(auth proton.Auth) {
		s.authMu.Lock()
		s.AccessToken = auth.AccessToken
		s.RefreshToken = auth.RefreshToken
		s.authMu.Unlock()
		if s.onRenewal != nil {
			s.onRenewal(s.AsCredential())
		}
	})
}

// Close tears down the session's clients and wipes unlocked keyrings
// from memory. Safe to call multiple times.
func (s *Session) Close() {
	if s.userKR != nil {
		s.userKR.ClearPrivateParams()
		s.userKR = nil
	}
	for _, kr := range s.addrKRs {
		kr.ClearPrivateParams()
	}
	s.addrKRs = nil
	s.addrs = nil
	if s.mainShareKR != nil {
		s.mainShareKR.ClearPrivateParams()
		s.mainShareKR = nil
	}
	s.defaultAddrKR = nil
	s.ownKeys = nil
	s.mainShare = nil
	s.rootLink = nil
	s.cacheMu.Lock()
	s.linkCache = nil
	s.krCache = nil
	s.attrCache = nil
	s.cacheMu.Unlock()
	if s.c != nil {
		s.c.Close()
		s.c = nil
	}
	if s.m != nil {
		s.m.Close()
		s.m = nil
	}
}
