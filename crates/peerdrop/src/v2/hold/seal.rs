//! Local, bounded-memory file framing for §11.11. No network or destination path here.

use std::io::{Read, Seek, SeekFrom, Write};

use aes_gcm_siv::{
    Aes256GcmSiv, KeyInit,
    aead::{Aead, Payload},
};
use data_encoding::{BASE64, BASE64URL_NOPAD, HEXLOWER};
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::X25519HkdfSha256 as KemX,
};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{Invalid, MAX_INT, Permission, Statement, hex};
use crate::wire::valid_id;

pub const BLOCK: u64 = 1 << 20;
const TAG: u64 = 16;
const PROOF: &[u8] = b"peerdrop x-peerdrop-hold proof v1\0";
type Key = [u8; 32];
type Public = <KemX as Kem>::PublicKey;
type Private = <KemX as Kem>::PrivateKey;

fn require(ok: bool) -> Result<(), Invalid> {
    ok.then_some(()).ok_or(Invalid)
}

fn count(size: u64) -> u64 {
    size.div_ceil(BLOCK).max(1)
}

/// Exact space to reserve, including the tag of an empty file.
pub fn sealed_bytes(size: u64) -> Result<u64, Invalid> {
    let n = count(size);
    require(n <= 1 << 32)?;
    Ok(size + TAG * n)
}

pub fn original_bytes(z: u64) -> Result<u64, Invalid> {
    let n = z.div_ceil(BLOCK + TAG);
    require((1..=1 << 32).contains(&n))?;
    let size = z.checked_sub(TAG * n).ok_or(Invalid)?;
    require(sealed_bytes(size)? == z)?;
    Ok(size)
}

pub(super) fn new_key() -> (Key, String) {
    let (sk, pk) = KemX::gen_keypair_with_rng(&mut rand::rng());
    (sk.to_bytes().into(), HEXLOWER.encode(&pk.to_bytes()))
}

fn public(p: &Permission) -> Result<Public, Invalid> {
    let raw = hex::<32>(p.seal_key.as_deref().ok_or(Invalid)?)?;
    Public::from_bytes(&raw).map_err(|_| Invalid)
}

impl Permission {
    /// Parsing the public key alone cannot establish that encapsulation will work.
    #[must_use]
    pub fn can_seal(&self) -> bool {
        public(self).is_ok_and(|pk| KemX::encap_with_rng(&pk, None, &mut rand::rng()).is_ok())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub delivery_id: String,
    pub item_id: String,
    pub name: String,
    pub modified_ms: Option<u64>,
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Invalid> {
    out.extend(
        u16::try_from(bytes.len())
            .map_err(|_| Invalid)?
            .to_be_bytes(),
    );
    out.extend(bytes);
    Ok(())
}

impl Item {
    pub(super) fn encode(&self) -> Result<Vec<u8>, Invalid> {
        let name = self.name.as_bytes();
        require(
            valid_id(&self.delivery_id)
                && valid_id(&self.item_id)
                && (1..=255).contains(&name.len())
                && !matches!(self.name.as_str(), "." | "..")
                && !name
                    .iter()
                    .any(|b| b.is_ascii_control() || matches!(b, b'/' | b'\\'))
                && !(name[0].is_ascii_alphabetic() && name.get(1) == Some(&b':'))
                && self.modified_ms.is_none_or(|t| t <= MAX_INT),
        )?;
        let mut out = Vec::new();
        for s in [&self.delivery_id, &self.item_id, &self.name] {
            field(&mut out, s.as_bytes())?;
        }
        out.push(u8::from(self.modified_ms.is_some()));
        out.extend(self.modified_ms.unwrap_or_default().to_be_bytes());
        Ok(out)
    }

    fn decode(mut bytes: &[u8]) -> Result<Self, Invalid> {
        let mut text = || {
            let mut n = [0; 2];
            bytes.read_exact(&mut n).map_err(|_| Invalid)?;
            let (part, rest) = bytes
                .split_at_checked(u16::from_be_bytes(n).into())
                .ok_or(Invalid)?;
            bytes = rest;
            String::from_utf8(part.to_vec()).map_err(|_| Invalid)
        };
        let delivery_id = text()?;
        let item_id = text()?;
        let name = text()?;
        let (flag, rest) = bytes.split_first().ok_or(Invalid)?;
        let (time, pad) = rest.split_at_checked(8).ok_or(Invalid)?;
        let value = u64::from_be_bytes(time.try_into().map_err(|_| Invalid)?);
        require((*flag == 1 || (*flag == 0 && value == 0)) && pad.iter().all(|&v| v == 0))?;
        let item = Self {
            delivery_id,
            item_id,
            name,
            modified_ms: (*flag == 1).then_some(value),
        };
        item.encode()?;
        Ok(item)
    }
}

/// The holder compares this with its reservation. The recipient reconstructs it from verified evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub holder: String,
    pub hold_id: String,
    pub upload_id: String,
    pub sealed_bytes: u64,
    pub expires_at_ms: u64,
    pub permission: Statement,
}

impl Context {
    pub(super) fn digest(&self, p: &Permission) -> Result<Key, Invalid> {
        original_bytes(self.sealed_bytes)?;
        require(
            valid_id(&self.hold_id)
                && valid_id(&self.upload_id)
                && self.holder != p.sender
                && self.holder != p.recipient
                && (p.holder.as_str() == super::ANY || p.holder.as_str() == self.holder)
                && self.sealed_bytes <= p.max_sealed_bytes
                && self.expires_at_ms <= p.expires_at_ms
                && p.seal_key.is_some(),
        )?;
        let mut bytes = b"peerdrop x-peerdrop-hold placement v1\0".to_vec();
        for peer in [&p.sender, &self.holder, &p.recipient] {
            bytes.extend(hex::<32>(peer)?);
        }
        field(&mut bytes, self.hold_id.as_bytes())?;
        field(&mut bytes, self.upload_id.as_bytes())?;
        bytes.extend(self.sealed_bytes.to_be_bytes());
        bytes.extend(self.expires_at_ms.to_be_bytes());
        field(
            &mut bytes,
            &BASE64URL_NOPAD
                .decode(self.permission.body.as_bytes())
                .map_err(|_| Invalid)?,
        )?;
        bytes.extend(hex::<64>(&self.permission.sig)?);
        Ok(blake3::hash(&bytes).into())
    }
}

pub(super) struct Segments {
    pub size: u64,
    c: Key,
    secret: Zeroizing<Key>,
}

impl Segments {
    pub fn count(&self) -> u64 {
        count(self.size)
    }

    pub fn length(&self, i: u64) -> Result<usize, Invalid> {
        require(i < count(self.size))?;
        usize::try_from((self.size - i * BLOCK).min(BLOCK)).map_err(|_| Invalid)
    }

    pub fn transform(&self, i: u64, bytes: &[u8], opening: bool) -> Result<Vec<u8>, Invalid> {
        let n = count(self.size);
        require(bytes.len() == self.length(i)? + if opening { 16 } else { 0 })?;
        let mut aad = b"peerdrop x-peerdrop-hold segment v1\0".to_vec();
        aad.extend(self.c);
        for number in [self.size, n, i] {
            aad.extend(number.to_be_bytes());
        }
        aad.push(u8::from(i + 1 == n));
        let mut material = Zeroizing::new([0; 44]);
        hkdf::Hkdf::<sha2::Sha256>::new(Some(&self.c), self.secret.as_ref())
            .expand(&aad, material.as_mut())
            .map_err(|_| Invalid)?;
        let cipher = Aes256GcmSiv::new_from_slice(&material[..32]).map_err(|_| Invalid)?;
        let nonce = aes_gcm_siv::Nonce::try_from(&material[32..]).map_err(|_| Invalid)?;
        let input = Payload {
            msg: bytes,
            aad: &aad,
        };
        if opening {
            cipher.decrypt(&nonce, input)
        } else {
            cipher.encrypt(&nonce, input)
        }
        .map_err(|_| Invalid)
    }
}

fn info(c: &Key, t: &Key) -> Key {
    let mut h = blake3::Hasher::new();
    h.update(b"peerdrop x-peerdrop-hold envelope v1\0")
        .update(c)
        .update(t);
    h.finalize().into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub envelope: String,
    pub proof: Statement,
}

#[derive(Serialize)]
struct Proof<'a> {
    upload_id: &'a str,
    sealed_bytes: u64,
    expires_at_ms: u64,
    context_blake3: String,
    sealed_blake3: String,
    envelope_blake3: String,
}

pub(super) struct Verified {
    pub ctx: Context,
    pub p: Permission,
    pub c: Key,
    pub t: Key,
    pub e: Vec<u8>,
}

impl Evidence {
    pub(super) fn verify(
        &self,
        recipient: &str,
        holder: &str,
        id: &str,
        sender: &str,
        permission: &Statement,
    ) -> Result<Verified, Invalid> {
        let p = Permission::read(permission, recipient)?;
        require(p.sender == sender)?;
        let body = self.proof.open(&p.sender, PROOF)?;
        let ctx = Context {
            holder: holder.into(),
            hold_id: id.into(),
            upload_id: body.id("upload_id")?.into(),
            sealed_bytes: body.number("sealed_bytes")?,
            expires_at_ms: body.number("expires_at_ms")?,
            permission: permission.clone(),
        };
        let c = ctx.digest(&p)?;
        require(self.envelope.len() == 748)?;
        let e = BASE64
            .decode(self.envelope.as_bytes())
            .map_err(|_| Invalid)?;
        require(
            e.len() == 560
                && body.hex("context_blake3")? == HEXLOWER.encode(&c)
                && body.hex("envelope_blake3")? == blake3::hash(&e).to_hex().as_str(),
        )?;
        let t = hex(body.hex("sealed_blake3")?)?;
        Ok(Verified { ctx, p, c, t, e })
    }

    /// H supplies the authenticated sender, its own reservation and the measured length and digest.
    /// This does not check current consent, persist a file or confirm a save.
    pub fn check(
        &self,
        recipient: &str,
        sender: &str,
        reserved: &Context,
        bytes: u64,
        digest: &Key,
    ) -> Result<(), Invalid> {
        let v = self.verify(
            recipient,
            &reserved.holder,
            &reserved.hold_id,
            sender,
            &reserved.permission,
        )?;
        require(
            v.ctx == *reserved
                && v.t == *digest
                && bytes == reserved.sealed_bytes
                && v.p.can_seal(),
        )
    }
}

pub(super) struct Sealer<'a> {
    pub ctx: &'a Context,
    pub permission: &'a Permission,
    pub secret: Key,
    pub item: &'a Item,
    pub previous: Option<&'a Evidence>,
}

impl Sealer<'_> {
    pub fn write(
        &self,
        key: &SecretKey,
        source: &mut (impl Read + Seek),
        output: &mut impl Write,
        at: Option<u64>,
    ) -> Result<Option<Evidence>, Invalid> {
        let size = original_bytes(self.ctx.sealed_bytes)?;
        let c = self.ctx.digest(self.permission)?;
        let segments = Segments {
            size,
            c,
            secret: Zeroizing::new(self.secret),
        };
        let start = at.unwrap_or_default();
        segments.length(start)?;
        source
            .seek(SeekFrom::Start(start * BLOCK))
            .map_err(|_| Invalid)?;
        let mut m = blake3::Hasher::new();
        let mut t = blake3::Hasher::new();
        for i in start..count(size) {
            let mut raw = vec![0; segments.length(i)?];
            source.read_exact(&mut raw).map_err(|_| Invalid)?;
            let sealed = segments.transform(i, &raw, false)?;
            output.write_all(&sealed).map_err(|_| Invalid)?;
            if at.is_some() {
                return Ok(None);
            }
            m.update(&raw);
            t.update(&sealed);
        }
        require(source.read(&mut [0]).map_err(|_| Invalid)? == 0)?;
        let t: Key = t.finalize().into();
        let p = self.permission;
        if let Some(old) = self.previous {
            old.check(&p.recipient, &p.sender, self.ctx, self.ctx.sealed_bytes, &t)?;
            return Ok(Some(old.clone()));
        }
        let mut record = Zeroizing::new(Vec::with_capacity(512));
        record.extend(self.secret);
        record.extend(size.to_be_bytes());
        record.extend(m.finalize().as_bytes());
        record.extend(self.item.encode()?);
        record.resize(512, 0);
        let (enc, ciphertext) =
            hpke::single_shot_seal_with_rng::<ChaCha20Poly1305, HkdfSha256, KemX>(
                &OpModeS::Base,
                &public(p)?,
                &info(&c, &t),
                &record,
                &[],
                &mut rand::rng(),
            )
            .map_err(|_| Invalid)?;
        let mut e = enc.to_bytes().to_vec();
        e.extend(ciphertext);
        let proof = Statement::sign(
            key,
            PROOF,
            &Proof {
                upload_id: &self.ctx.upload_id,
                sealed_bytes: self.ctx.sealed_bytes,
                expires_at_ms: self.ctx.expires_at_ms,
                context_blake3: HEXLOWER.encode(&c),
                sealed_blake3: HEXLOWER.encode(&t),
                envelope_blake3: blake3::hash(&e).to_hex().to_string(),
            },
        )?;
        Ok(Some(Evidence {
            envelope: BASE64.encode(&e),
            proof,
        }))
    }
}

/// What only the recipient's private key shows.
pub(super) struct Opened {
    pub item: Item,
    /// The BLAKE3 digest of the plain file.
    pub m: blake3::Hash,
    pub segments: Segments,
}

impl Verified {
    /// Opens the envelope alone.
    pub fn envelope(&self, private: &Key) -> Result<Opened, Invalid> {
        let key = Private::from_bytes(private).map_err(|_| Invalid)?;
        let enc = <KemX as Kem>::EncappedKey::from_bytes(&self.e[..32]).map_err(|_| Invalid)?;
        let record = Zeroizing::new(
            hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, KemX>(
                &OpModeR::Base,
                &key,
                &enc,
                &info(&self.c, &self.t),
                &self.e[32..],
                &[],
            )
            .map_err(|_| Invalid)?,
        );
        let size = original_bytes(self.ctx.sealed_bytes)?;
        require(record.len() == 512 && record[32..40] == size.to_be_bytes())?;
        Ok(Opened {
            item: Item::decode(&record[72..])?,
            m: blake3::Hash::from_slice(&record[40..72]).map_err(|_| Invalid)?,
            segments: Segments {
                size,
                c: self.c,
                secret: Zeroizing::new(record[..32].try_into().map_err(|_| Invalid)?),
            },
        })
    }

    pub fn open(
        &self,
        private: &Key,
        source: &mut impl Read,
        partial: &mut impl Write,
    ) -> Result<Item, Invalid> {
        let opened = self.envelope(private)?;
        let segments = &opened.segments;
        let mut m = blake3::Hasher::new();
        let mut t = blake3::Hasher::new();
        for i in 0..segments.count() {
            let mut raw = vec![0; segments.length(i)? + 16];
            source.read_exact(&mut raw).map_err(|_| Invalid)?;
            t.update(&raw);
            let plain = segments.transform(i, &raw, true)?;
            m.update(&plain);
            partial.write_all(&plain).map_err(|_| Invalid)?;
        }
        require(
            source.read(&mut [0]).map_err(|_| Invalid)? == 0
                && t.finalize().as_bytes() == &self.t
                && m.finalize() == opened.m,
        )?;
        Ok(opened.item)
    }
}
