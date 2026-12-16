# ADR 0437: A pass can be checked with a public key

- Status: Proposed
- Date: 2026-12-15
- Builds on [ADR 0436](0436-a-pass-from-another-system-signs-someone-in-to-the-editor.md), which stays as it was.

## Context

A pass (ADR 0436) is signed with a key the editor and the other system share. That works, but the
shared key has three costs:

- **It is copied by hand**, or by a script, from the other system into the editor's host. Every copy
  is a secret moving between two dashboards.
- **It can sign passes as well as check them.** Anyone who reads it from the editor's host, or from
  a backup of that host's settings, can sign in to that editor as any pass account, and make new ones.
- **Changing it breaks every editor at once.** A studio that looks after many sites, and works its
  per-site keys out from one secret, has to copy a new key into every host when that secret changes.

The studio that asked for passes now runs many editors, one per client blog, and already signs
passes for other client software with a private key, publishing the public half (Potomac HQ's
decision 0161).

## Decision

- **A second kind of pass, checked with a public key.** `v2.<kid>.<claims>.<signature>`:
  - `kid` names the key that signed it: 1 to 64 letters, digits, `-` and `_`.
  - The claims are the same base64url JSON as a `v1` pass, with the same rules for `aud`, `exp`,
    `jti` and `sub`.
  - The signature is Ed25519 over `v2.<kid>.<claims>`, base64url.
  - Everything ADR 0436 says about what a pass may do, and about taking one once, holds unchanged.
- **Where the public keys are.** `OPENBLOG_PASS_KEYS` is the `https://` address of a JSON Web Key
  Set the other system publishes.
  - Only Ed25519 keys are read from it (`kty` `OKP`, `crv` `Ed25519`, a 32-byte `x`, a `kid`). A
    key with another `alg` or `use` is left out.
  - It is in the environment, beside `OPENBLOG_PASS_KEY`, not in `openblog.json`. Like the shared
    key, it decides who may come in, so it is set where the host's other secrets are set, not in a
    file anyone who can publish may change.
  - The address must be `https`, with no user name, password or fragment.
- **The editor holds nothing secret for it.** A leaked host gives no one a way to sign in anywhere,
  and the other system can change its private key without anyone touching the editor.
- **Reading the keys.**
  - The editor reads the key set when it starts.
  - It reads it again when a pass names a key it doesn't have, at most once a minute, so a pass
    signed after a key change works on the first try and a stream of made-up key names can't make
    it ask over and over.
  - It is read with the same rules as any other address the editor fetches: public addresses
    only, no redirects, five seconds, 64 KB at most.
  - If it can't be read, the keys it had still work, and the reason goes to the log.
- **Both kinds can be on at once.** With both `OPENBLOG_PASS_KEY` and `OPENBLOG_PASS_KEYS` set, a
  `v1` pass is checked with the first and a `v2` pass with the second. With only one set, a pass of
  the other kind is refused. That lets a site move from one to the other without a moment where
  nobody can get in.
- **Every refusal still reads the same** to the person holding the pass. A pass signed with a key
  the editor doesn't know is one more reason in the log.
- At start the editor says which kinds of pass are on, and how many public keys it read.

## Consequences

- A site with neither variable set behaves exactly as before, and one with only
  `OPENBLOG_PASS_KEY` behaves exactly as ADR 0436 says.
- Whoever controls the key set's address, or the other system's private key, can sign anyone in.
  That is the same trust ADR 0436 gives the other system, now without a copy of it on the editor's
  host.
- An editor that can't reach the key set when it starts, and has never read it, refuses `v2`
  passes until it can.
- One more dependency is used directly: `ring`, already built into the editor through its HTTPS
  client, for Ed25519. Nothing new is downloaded or compiled.
