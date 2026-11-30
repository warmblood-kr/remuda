# Operator Browser standby

A paired iPad can use a second gateway to reach the same cluster sessions. The iPad keeps its device key in Keychain. For terminal access, the active gateway verifies the session instance before submitting each new input. An unconfirmed write stays unconfirmed so the user can inspect the terminal before choosing to submit again.

## Configure a standby

1. Admit the issuer and standby as cluster nodes. Verify that both can reach your session nodes and that the iPad can reach both gateway addresses.
2. On the standby, place the issuer's raw 32-byte Noise public key in `operator-grant-writer` in the cluster state directory. Use a private file (mode 0600 on Unix). Only the pinned, currently admitted issuer can update operator leases there.
3. On the issuer, run `remuda cluster invite --standby NODE`. Add `--terminal` for terminal input and `--documents` for document access. Paste the invitation or scan its QR with the iPad. The app reports the standby ready after that gateway acknowledges the lease.
4. For Drive, configure `ipad-drive.json` on each serving node with the intended folder, for example `{"directory":"remuda:///shared"}`. To allow Open Document delivery from a source node via the gateways, place a JSON array of those gateway fingerprints in the source node's private `operator-document-gateways.json` file in cluster state. This grants those admitted gateways authority to relay a document-scoped device identity to that source. Retain the source's Drive and session workdir policies.

The standby renews its lease through the issuer while the app is connected. Each lease is valid for at most five minutes. When the issuer stays down beyond expiry, the standby denies access until a fresh lease is available. Run `remuda cluster revoke-operator CLIENT_PUBLIC_KEY` on the issuer with the device's Base64 public key. If the standby is offline, the issuer records the revocation immediately. Retry the command to deliver the same revocation to the standby when it returns.

Legacy client invitations keep their existing permissions. Use an operator invitation to enroll a device for standby access.
