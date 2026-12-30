#!/usr/bin/env python3
"""Independent Web Push check (Python `cryptography`, not the Rust code under test).

    webpush_check.py BODY_FILE UA_PRIVATE_B64URL AUTH_B64URL AUTHORIZATION_HEADER

Decrypts an RFC 8291 aes128gcm body and verifies the RFC 8292 VAPID JWT.
Prints JSON: {"plaintext": ..., "claims": {...}, "k": ...}.
"""
import base64, json, struct, sys
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.utils import encode_dss_signature
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF


def b64d(s):
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def hkdf(salt, ikm, info, n):
    return HKDF(algorithm=hashes.SHA256(), length=n, salt=salt, info=info).derive(ikm)


body = open(sys.argv[1], "rb").read()
ua_priv = ec.derive_private_key(int.from_bytes(b64d(sys.argv[2]), "big"), ec.SECP256R1())
auth = b64d(sys.argv[3])
header = sys.argv[4]

salt, rs, idlen = body[:16], struct.unpack(">I", body[16:20])[0], body[20]
as_pub_bytes = body[21:21 + idlen]
ct = body[21 + idlen:]
assert rs >= 18 and len(ct) <= rs, "single record"
as_pub = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), as_pub_bytes)
ecdh = ua_priv.exchange(ec.ECDH(), as_pub)
ua_pub_bytes = ua_priv.public_key().public_bytes(
    encoding=__import__("cryptography.hazmat.primitives.serialization", fromlist=["Encoding"]).Encoding.X962,
    format=__import__("cryptography.hazmat.primitives.serialization", fromlist=["PublicFormat"]).PublicFormat.UncompressedPoint)
ikm = hkdf(auth, ecdh, b"WebPush: info\x00" + ua_pub_bytes + as_pub_bytes, 32)
cek = hkdf(salt, ikm, b"Content-Encoding: aes128gcm\x00", 16)
nonce = hkdf(salt, ikm, b"Content-Encoding: nonce\x00", 12)
plain = AESGCM(cek).decrypt(nonce, ct, None)
plain = plain.rstrip(b"\x00")
assert plain.endswith(b"\x02"), "last record delimiter"
plain = plain[:-1]

# VAPID: "vapid t=<jwt>, k=<public key>"
parts = dict(p.strip().split("=", 1) for p in header[len("vapid "):].split(","))
jwt, k = parts["t"], parts["k"]
h, c, s = jwt.split(".")
assert json.loads(b64d(h)) == {"typ": "JWT", "alg": "ES256"}
sig = b64d(s)
assert len(sig) == 64
der = encode_dss_signature(int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big"))
vapid_pub = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), b64d(k))
vapid_pub.verify(der, f"{h}.{c}".encode(), ec.ECDSA(hashes.SHA256()))
print(json.dumps({"plaintext": plain.decode(), "claims": json.loads(b64d(c)), "k": k}))
