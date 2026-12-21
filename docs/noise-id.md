# Noise ID on independent servers

**A Noise ID belongs to the person who holds its private key.** Create it locally when you first choose to link an account. Your first server can disappear without taking the ID with it. You can have a different nickname, username, password and role on every server. There is no global name registry, lookup service or central reset desk.

## Two friends, two servers

Suppose Mara and Jules have DMs on both After Hours and Studio. They want their next conversation to happen on After Hours.

1. Each person signs in independently on both servers. In a trusted Noise client each links their own Noise ID on the servers they choose. An account with the same name elsewhere stays unrelated.
2. On each server, send each other a normal DM. Only after both people have sent a message can either see the other’s linked ID. Compare the **full** IDs using a separate channel you already trust if the identity of the other person matters. The short form in a profile is for recognition. A signature proves control of a key. It cannot prove who chose a nickname.
3. In the After Hours DM, one person proposes using that conversation for future messages. Check the home server and the other person's ID. The other person can decline. Both signatures are needed.
4. Apply the signed agreement to the matching Studio conversation. Studio checks both participants and signatures. Until the agreement is applied, Studio knows nothing about it. Independent servers do not exchange account lists.
5. Read previous Studio messages on Studio. New ordinary messages belong on After Hours. If it is offline, wait or explicitly undo the link. Noise must never quietly send a private message to another server.

Linking does not copy, merge or back up chat logs. Each host's retention policy, permissions and availability still apply. Channel IDs, read positions and attachment IDs mean something only on their own host. Host-generated invitations remain on the host where the call takes place. Old clients can read the original history but may only show a send error when they try to write to a linked secondary conversation.

## Privacy and recovery

- **Choose one address per server for linking.** If the same server is saved under a domain and a LAN address, the first linked address checked on this PC keeps the link. You can still sign in through either address. The launcher names both addresses and the one that holds the link. To move the link, verify the destination with the operator and remove the address that holds it from the launcher. A new server pin requires explicit approval in Windows. Saving a new session cannot move a link.
- **Keep a working backup.** If Windows cannot read the local ID, the launcher can restore a verified backup after you confirm replacement. It preserves a separate copy of the damaged key first. Canceling before the restore commits leaves the old key in place. A backup contains the ID key alone. Restoring it keeps home conversation history, so a revision used before cannot be signed again.
- **Local safeguards repair only from trusted state.** Next to the ID, Noise records which address holds each server link and the home conversation revisions it has signed. Each save writes a protected copy first, so the copy is never older than the record. If a record cannot be read, Noise restores it from the copy and keeps the damaged file. If both are damaged, Noise rebuilds the server links from the links your saved servers hold, but only when every server is saved under one address. Home conversation history is never rebuilt. A partial history could repeat a revision, so signing home conversations stays paused until you restore `route_epochs.bin` from a backup of that Windows profile. If Windows blocks a record, Noise changes nothing and asks you to restart. The launcher explains each case. Nothing deletes or resets these records.
- **Link only where you want to be recognised.** The app limits the profile field to the account owner and two-way DM contacts. Opening a DM or exchanging voice invitations never qualifies. The operator of each linked host can see the same public key. Two such operators could correlate accounts. Keep an account unlinked if this is a concern.
- **The host still runs the chat.** Noise ID does not add end-to-end encryption, replace a password, bypass a ban, recover a deleted message or make a malicious host trustworthy. An operator can change their own database or the pages they serve.
- **Use the local launcher for recovery.** Keep an encrypted backup on a different device and keep its passphrase separately. Never type that passphrase into a server's page. A copy of both can be used to impersonate the ID. Restoring the key on another PC leaves the original copy valid.
- **If the only key and backup are gone**, keep signing in normally to accounts you control. Create a different ID, remove the old link on each reachable server, verify the new ID with contacts and agree again. A compromised key requires the same care. There is no global revocation switch. Clearing a link on one server does not contact the others.
- **A browser session remains local to its origin.** Set up and sign links in the Windows app. Web and installed web clients can use an agreement recorded by their server. They must never request the Windows recovery file, a signing seed or another server's session. A future native iOS signer can use the [system keychain](https://developer.apple.com/documentation/security/keychain-services).

## Engineering rationale

| Candidate | What it provides | Why it does or does not fit |
| --- | --- | --- |
| First server issues the ID | Easy discovery by server address | Long-term control depends on the first operator and domain. Local account numbers collide on other hosts. |
| Random UUID users copy between profiles | Portable label | Anyone can copy it. It cannot authorise changing another person's conversation. |
| One user-held signing key with explicit per-server linkage | Independent verification and local nicknames | Chosen for Noise. Recovery is the holder's responsibility and reuse makes linked accounts recognisable. |
| Different keys per relationship | Less correlation | Needs private introductions for each friend and more complex recovery. A shared public verification key would defeat that privacy benefit. |
| Shared identity directory | Easier lookup, recovery and key changes | Every server would depend on a common authority. Noise has no such service. |

The [W3C analysis of correlation risks](https://www.w3.org/TR/did/#did-correlation-risks) explains why reusing a verification key can link otherwise separate profiles. The [Matrix cross-signing model](https://spec.matrix.org/latest/client-server-api/#cross-signing) separates user identity from individual devices. That is a useful direction for future device-specific revocation. Today a restored backup is another copy of the same signing key. [Signal's safety number guidance](https://support.signal.org/hc/en-us/articles/360007060632-What-is-a-safety-number-and-why-do-I-see-that-it-changed) illustrates why comparing the full value through a trusted channel matters after a change.

### Trust boundaries

- Server pages are independent applications. [Browser storage isolation](https://developer.mozilla.org/en-US/docs/Web/Security/Defenses/Same-origin_policy) keeps their sessions apart. [WebAuthn credentials](https://www.w3.org/TR/webauthn-2/#relying-party-identifier) are scoped to a relying party. A passkey for an arbitrary host cannot be used as a single signing credential on unrelated hosts.
- Even an unexportable browser key could be used by hostile code executing in its origin. See the [Web Crypto security considerations](https://www.w3.org/TR/webcrypto/#security-considerations). Keep signing in trusted local code. On Windows use [user-scoped DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) at rest and explicit local confirmation before releasing a proof. A hostile process running as the same Windows user is outside that protection.
- Bind a short-lived single-use challenge to the approved origin, server pin, local member, public key and issuance time. An authenticated local account is required. Requesting pages cannot supply an arbitrary payload to sign.
- Both participants sign an agreement identifying their key pair, the home server pin, exact home DM and increasing revision. Verify the complete agreement on each host. Keep a high-water mark to reject stale revisions on that host. No revision counter can reveal a later decision a disconnected host has never seen.
- A signed route grants no access. Require the destination's normal authentication, exact server pin, DM membership and matching pair. Do not follow a URL supplied by a peer. If the destination cannot be verified, leave the original history available and fail closed for sending.
- Each host can enforce the agreement it has seen. **No global consistency is promised during disconnection.** Two independently created conversations cannot be made atomic across unrelated operators. Never reconcile by copying history or silently resending an outbox entry to another server.
