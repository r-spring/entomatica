# Packaging a protocol 1 add-on

An add-on declares its data needs in `manifest.json`. The publisher signs
the exact files and target in a separate `package.json`. Entomatica checks
both before considering a grant. A signature establishes who signed the
bytes. It cannot establish that the program is safe to run.

## Prepare the directory

Select an absolute directory outside all projects. Do not discover packages
via workspace files, environment variables or startup scripts. Put these
files directly in the directory.

| File | Required content |
|---|---|
| `manifest.json` | The five-field UTF-8 declaration. See `examples/manifest.json`. Preserve the exact bytes, including line endings. |
| `package.json` | A UTF-8 object with exactly two fields, `inventory` and `signature`. |
| Payload | One to 128 files totaling at most 67,108,864 bytes. Select one nonempty file as the entry point. |

Each JSON file may contain at most 65,536 bytes including whitespace.
Reject duplicate keys, unknown fields, extra files, nested directories,
links, reparse points and alternate data streams. A payload name contains
1–128 ASCII letters, digits, underscores or hyphens. No file extension or
path separators. Names must be unique ignoring ASCII case. Avoid the
reserved names CON, PRN, AUX, NUL, COM0 through COM9 and LPT0 through LPT9
in any case. The entry name must match the listed file exactly.

## Sign the inventory

Use the `package` definition in `counter.schema.json` to check the envelope
shape. Use this order to produce the signed inventory bytes.

| Order | Key | Value |
|---|---|---|
| 1 | `manifest_sha256` | SHA-256 of the complete manifest file |
| 2 | `publisher` | Ed25519 public key, 32 bytes |
| 3 | `platform` | `linux-x64` or `windows-x64`, matching the native host |
| 4 | `entry` | One payload name |
| 5 | `files` | An array in the publisher's chosen order. Each object has `name`, `bytes` and `sha256` in that order. Use the exact size and SHA-256 of the full file. |

Encode keys, signatures and digests as lowercase hexadecimal. Preserve array
order. Serialize the inventory alone as compact UTF-8 JSON with the field
order above, ordinary decimal integer lengths, no whitespace between tokens
and no trailing newline. The signed message consists of the ASCII string
`entomatica-package-v1`, one LF byte, then the serialized inventory.

1. Sign the message with Ed25519. Place the 64-byte signature in the
   envelope's `signature` field. Keep the private key out of the package.
2. Compute SHA-256 of that same message for the approval digest.
3. Distribute the public key through a trusted channel separate from the
   package. Pinning a key supplied by the downloaded directory itself would
   let anyone replace both the payload and the claimed publisher.

## Verify and update

In a trusted project, the user runs
`entomatica addons verify --package <dir> --publisher <key>`. Replace both
placeholders. Review the package ID, version, target, requested fields,
digest, compatibility, availability and sample record. Verification does
not start code. A compatible manifest may still have no supported sandbox.

For an update, stop the session, verify the new directory and compare the
entire approval digest. Even a line-ending change to the manifest needs a
new signature. A different publisher needs a new independent key check.
Start only with fresh approval and an available platform. An executable
must come from the verified bytes, never a later lookup by filename.
