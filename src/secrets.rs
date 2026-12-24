//! 密钥加密存储：优先 TPM（Windows CNG Platform Crypto Provider），失败自动降级 DPAPI。
//! 加密原语全部使用成熟公开 crate：aes-gcm（AES-256-GCM）、argon2（Argon2id）、getrandom。
//! Windows 平台调用 windows crate 封装的 CNG / DPAPI，不自行实现密码学。
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

pub const SCHEME_TPM: &str = "tpm-rsa-oaep-sha256";
pub const SCHEME_DPAPI: &str = "dpapi-user";
const APP_ENTROPY: &[u8] = b"TikuBridge.Secrets.v1";
pub const TPM_KEY_NAME: &str = "TikuBridge.Secrets.v1";
pub const TOKEN_TPM_KEY_NAME: &str = "TikuBridge.ApiToken.v1";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredSecrets {
    #[serde(rename = "apiKey", default)]
    pub api_key: String,
    #[serde(rename = "visionApiKey", default)]
    pub vision_api_key: String,
}

#[derive(Clone, Debug)]
pub struct SaveOutcome {
    pub scheme: String,
    /// TPM 失败时记录具体原因（用于界面和日志排查），成功时为 None。
    pub tpm_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Envelope {
    v: u32,
    scheme: String,
    #[serde(default)]
    passphrase: bool,
    #[serde(default)]
    salt: String,
    #[serde(default)]
    dev_nonce: String,
    #[serde(default)]
    dev_blob: String,
    nonce: String,
    ciphertext: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    tpm_error: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretError {
    NotFound,
    Locked,
    WrongPassphrase,
    ForeignMachine,
    Corrupt(String),
    Unsupported(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretError::NotFound => write!(f, "未配置密钥"),
            SecretError::Locked => write!(f, "需要启动口令解锁"),
            SecretError::WrongPassphrase => write!(f, "启动口令错误"),
            SecretError::ForeignMachine => write!(f, "密钥文件不属于本机/当前用户（换机或换用户后无法解密）"),
            SecretError::Corrupt(e) => write!(f, "密钥文件损坏或被篡改: {e}"),
            SecretError::Unsupported(e) => write!(f, "本机不支持设备加密: {e}"),
        }
    }
}

pub fn secrets_path(config_path: &Path) -> PathBuf {
    config_path.parent().map(|p| p.join("secrets.bin"))
        .unwrap_or_else(|| PathBuf::from("secrets.bin"))
}

pub struct EnvelopeMeta {
    pub scheme: String,
    pub passphrase: bool,
    pub tpm_error: Option<String>,
}

pub fn read_meta(path: &Path) -> Option<EnvelopeMeta> {
    let s = fs::read_to_string(path).ok()?;
    let env: Envelope = serde_json::from_str(&s).ok()?;
    Some(EnvelopeMeta {
        scheme: env.scheme,
        passphrase: env.passphrase,
        tpm_error: if env.tpm_error.trim().is_empty() { None } else { Some(env.tpm_error) },
    })
}

fn rand_bytes(n: usize) -> Result<Vec<u8>, String> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).map_err(|e| format!("rng: {e}"))?;
    Ok(v)
}

/// 生成本地 HTTP API 的访问令牌（32 字节随机数的十六进制表示）。
pub fn random_token() -> Result<String, String> {
    Ok(hex::encode(rand_bytes(32)?))
}

fn nonce12(bytes: &[u8]) -> Result<[u8; 12], String> {
    if bytes.len() != 12 { return Err("nonce 长度错误".to_string()); }
    let mut a = [0u8; 12];
    a.copy_from_slice(bytes);
    Ok(a)
}

fn aes_encrypt(key: &[u8], aad: &[u8], plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes key: {e}"))?;
    let nonce_bytes = rand_bytes(12)?;
    let nonce = Nonce::from(nonce12(&nonce_bytes)?);
    let ct = cipher.encrypt(&nonce, Payload { msg: plaintext, aad }).map_err(|e| format!("aes encrypt: {e}"))?;
    Ok((nonce_bytes, ct))
}

fn aes_decrypt(key: &[u8], aad: &[u8], nonce_bytes: &[u8], ct: &[u8]) -> Result<Vec<u8>, SecretError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let nonce = Nonce::from(nonce12(nonce_bytes).map_err(SecretError::Corrupt)?);
    cipher.decrypt(&nonce, Payload { msg: ct, aad }).map_err(|_| SecretError::Corrupt("AES-GCM 认证失败".to_string()))
}

fn derive_kek(passphrase: &str, salt: &[u8]) -> Result<[u8; 32], String> {
    use argon2::Argon2;
    let mut out = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut out)
        .map_err(|e| format!("argon2: {e}"))?;
    Ok(out)
}

fn aad_for(env: &Envelope) -> Vec<u8> {
    format!("{}|{}|{}|{}", env.v, env.scheme, env.passphrase, env.created_at).into_bytes()
}

/// 保存密钥：TPM 失败自动降级 DPAPI。返回实际使用的 scheme 和 TPM 失败原因。
pub fn save(path: &Path, data: &StoredSecrets, passphrase: Option<&str>) -> Result<SaveOutcome, String> {
    let mut plaintext = serde_json::to_vec(data).map_err(|e| format!("serialize: {e}"))?;
    let mut dek = rand_bytes(32)?;
    let created_at = chrono::Local::now().to_rfc3339();
    let result = (|| -> Result<(String, Option<String>, Option<Vec<u8>>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>), String> {
        // 1) 设备封装 DEK
        let (scheme, dev_blob, tpm_error) = protect_dek_device_detail(&dek)?;
        // 2) 可选口令层：再用 Argon2id 派生的 KEK 包一层 dev_blob
        let (dev_blob, dev_nonce, salt) = if let Some(pw) = passphrase {
            let salt = rand_bytes(16)?;
            let kek = derive_kek(pw, &salt)?;
            let (dn, db) = aes_encrypt(&kek, APP_ENTROPY, &dev_blob)?;
            (db, dn, salt)
        } else {
            (dev_blob, Vec::new(), Vec::new())
        };
        // 3) 用 DEK 加密密钥明文（AAD 与最终写入的元数据必须完全一致）
        let env_head = Envelope { v: 1, scheme: scheme.clone(), passphrase: passphrase.is_some(), salt: String::new(), dev_nonce: String::new(), dev_blob: String::new(), nonce: String::new(), ciphertext: String::new(), created_at: created_at.clone(), tpm_error: String::new() };
        let aad = aad_for(&env_head);
        let (nonce, ct) = aes_encrypt(&dek, &aad, &plaintext)?;
        Ok((scheme, tpm_error, Some(salt).filter(|s| !s.is_empty()), dev_nonce, dev_blob, nonce, ct))
    })();
    plaintext.zeroize();
    dek.zeroize();
    let (scheme, tpm_error, salt, dev_nonce, dev_blob, nonce, ct) = result?;
    let env = Envelope {
        v: 1,
        scheme,
        passphrase: passphrase.is_some(),
        salt: salt.map(|s| B64.encode(s)).unwrap_or_default(),
        dev_nonce: B64.encode(dev_nonce),
        dev_blob: B64.encode(dev_blob),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ct),
        created_at,
        tpm_error: tpm_error.clone().unwrap_or_default(),
    };
    if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
    let s = serde_json::to_string_pretty(&env).map_err(|e| format!("serialize env: {e}"))?;
    let tmp = path.with_extension("bin.tmp");
    fs::write(&tmp, s).map_err(|e| format!("write secrets: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename secrets: {e}"))?;
    Ok(SaveOutcome { scheme: env.scheme.clone(), tpm_error })
}

pub fn load(path: &Path, passphrase: Option<&str>) -> Result<StoredSecrets, SecretError> {
    if !path.exists() { return Err(SecretError::NotFound); }
    let s = fs::read_to_string(path).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let env: Envelope = serde_json::from_str(&s).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let mut dev_blob = B64.decode(&env.dev_blob).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    if env.passphrase {
        let pw = passphrase.ok_or(SecretError::Locked)?;
        let salt = B64.decode(&env.salt).map_err(|e| SecretError::Corrupt(e.to_string()))?;
        let mut kek = derive_kek(pw, &salt).map_err(SecretError::Corrupt)?;
        let dev_nonce = B64.decode(&env.dev_nonce).map_err(|e| SecretError::Corrupt(e.to_string()))?;
        let inner = aes_decrypt(&kek, APP_ENTROPY, &dev_nonce, &dev_blob);
        kek.zeroize();
        dev_blob = inner.map_err(|_| SecretError::WrongPassphrase)?;
    }
    let mut dek = unprotect_dek_device(&env.scheme, &dev_blob)?;
    let nonce = B64.decode(&env.nonce).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let ct = B64.decode(&env.ciphertext).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let aad = aad_for(&env);
    let plain = aes_decrypt(&dek, &aad, &nonce, &ct);
    dek.zeroize();
    let mut plain = plain?;
    let data: StoredSecrets = serde_json::from_slice(&plain).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    plain.zeroize();
    Ok(data)
}

pub fn delete(path: &Path) -> Result<(), String> {
    let scheme = read_meta(path).map(|m| m.scheme);
    if path.exists() { fs::remove_file(path).map_err(|e| format!("删除密钥文件失败: {e}"))?; }
    #[cfg(windows)]
    {
        // 只有 TPM 方案才有可撤销的机器级持久密钥；DPAPI 方案无法撤销同用户旧副本。
        if scheme.as_deref() == Some(SCHEME_TPM) {
            crate::secrets::win::delete_tpm_key()?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TokenEnvelope {
    v: u32,
    scheme: String,
    dev_blob: String,
    nonce: String,
    ciphertext: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    tpm_error: String,
}

fn token_aad(env: &TokenEnvelope) -> Vec<u8> {
    format!("{}|{}|{}|api-token", env.v, env.scheme, env.created_at).into_bytes()
}

/// 用本机 TPM/DPAPI 保护 API 令牌，不套启动口令层，便于服务启动时直接解密。
/// 换机或换 Windows 用户后无法解密，会由调用方重新生成令牌。
pub fn save_token(path: &Path, token: &str) -> Result<SaveOutcome, String> {
    let mut dek = rand_bytes(32)?;
    let created_at = chrono::Local::now().to_rfc3339();
    let result = (|| -> Result<(String, Option<String>, Vec<u8>, Vec<u8>, Vec<u8>), String> {
        let (scheme, dev_blob, tpm_error) = protect_token_dek(&dek)?;
        let head = TokenEnvelope {
            v: 1,
            scheme: scheme.clone(),
            dev_blob: String::new(),
            nonce: String::new(),
            ciphertext: String::new(),
            created_at: created_at.clone(),
            tpm_error: String::new(),
        };
        let aad = token_aad(&head);
        let (nonce, ct) = aes_encrypt(&dek, &aad, token.as_bytes())?;
        Ok((scheme, tpm_error, dev_blob, nonce, ct))
    })();
    dek.zeroize();
    let (scheme, tpm_error, dev_blob, nonce, ct) = result?;
    let env = TokenEnvelope {
        v: 1,
        scheme,
        dev_blob: B64.encode(dev_blob),
        nonce: B64.encode(nonce),
        ciphertext: B64.encode(ct),
        created_at,
        tpm_error: tpm_error.clone().unwrap_or_default(),
    };
    if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
    let s = serde_json::to_string_pretty(&env).map_err(|e| format!("serialize token env: {e}"))?;
    let tmp = path.with_extension("bin.tmp");
    fs::write(&tmp, s).map_err(|e| format!("write token: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename token: {e}"))?;
    Ok(SaveOutcome { scheme: env.scheme.clone(), tpm_error })
}

pub fn load_token(path: &Path) -> Result<String, SecretError> {
    if !path.exists() { return Err(SecretError::NotFound); }
    let s = fs::read_to_string(path).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let env: TokenEnvelope = serde_json::from_str(&s).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let dev_blob = B64.decode(&env.dev_blob).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let mut dek = unprotect_token_dek(&env.scheme, &dev_blob)?;
    let nonce = B64.decode(&env.nonce).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let ct = B64.decode(&env.ciphertext).map_err(|e| SecretError::Corrupt(e.to_string()))?;
    let aad = token_aad(&env);
    let plain = aes_decrypt(&dek, &aad, &nonce, &ct);
    dek.zeroize();
    let plain = plain?;
    String::from_utf8(plain).map_err(|e| SecretError::Corrupt(e.to_string()))
}

#[cfg(windows)]
pub use win::{protect_dek_device_detail, unprotect_dek_device};
#[cfg(windows)]
pub use win::{protect_token_dek, unprotect_token_dek};
#[cfg(windows)]
pub fn tpm_selftest() -> Result<(), String> { win::tpm_selftest() }
#[cfg(not(windows))]
pub fn tpm_selftest() -> Result<(), String> { Err("unsupported".to_string()) }
#[cfg(windows)]
pub fn tpm_init_key() -> Result<(), String> { win::tpm_init_key() }
#[cfg(not(windows))]
pub fn tpm_init_key() -> Result<(), String> { Err("unsupported".to_string()) }

#[cfg(not(windows))]
pub fn protect_dek_device_detail(_dek: &[u8]) -> Result<(String, Vec<u8>, Option<String>), String> {
    Err("本平台不支持 TPM/DPAPI".to_string())
}
#[cfg(not(windows))]
pub fn unprotect_dek_device(_scheme: &str, _blob: &[u8]) -> Result<Vec<u8>, SecretError> {
    Err(SecretError::Unsupported("本平台不支持 TPM/DPAPI".to_string()))
}
#[cfg(not(windows))]
pub fn protect_token_dek(_dek: &[u8]) -> Result<(String, Vec<u8>, Option<String>), String> {
    Err("本平台不支持 TPM/DPAPI".to_string())
}
#[cfg(not(windows))]
pub fn unprotect_token_dek(_scheme: &str, _blob: &[u8]) -> Result<Vec<u8>, SecretError> {
    Err(SecretError::Unsupported("本平台不支持 TPM/DPAPI".to_string()))
}


#[cfg(windows)]
mod win {
    use super::{SecretError, SCHEME_DPAPI, SCHEME_TPM, APP_ENTROPY, TPM_KEY_NAME, TOKEN_TPM_KEY_NAME};
    use std::ffi::c_void;
    use std::ptr;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{LocalFree, HLOCAL, NTE_BAD_KEYSET, NTE_NOT_FOUND};
    use windows::Win32::Security::Cryptography::{
        BCRYPT_OAEP_PADDING_INFO, CRYPT_INTEGER_BLOB, CERT_KEY_SPEC, CryptProtectData,
        CryptUnprotectData, NCryptCreatePersistedKey, NCryptDecrypt, NCryptDeleteKey, NCryptEncrypt,
        NCryptFinalizeKey, NCryptFreeObject, NCryptOpenKey, NCryptOpenStorageProvider,
        NCryptSetProperty, NCRYPT_FLAGS, NCRYPT_HANDLE, NCRYPT_KEY_HANDLE,
        NCRYPT_LENGTH_PROPERTY, NCRYPT_PAD_OAEP_FLAG,
        NCRYPT_PROV_HANDLE, CRYPTPROTECT_UI_FORBIDDEN,
    };

    fn to_pcwstr(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 使用 TPM（Platform Crypto Provider）封 DEK；失败返回 Err 由上层降级。
    fn tpm_protect(dek: &[u8]) -> Result<Vec<u8>, String> {
        tpm_protect_named(dek, TPM_KEY_NAME)
    }

    fn tpm_protect_named(dek: &[u8], key_name: &str) -> Result<Vec<u8>, String> {
        unsafe {
            let mut prov = NCRYPT_PROV_HANDLE(0);
            NCryptOpenStorageProvider(&mut prov, w!("Microsoft Platform Crypto Provider"), 0)
                .map_err(|e| format!("open provider: {e}"))?;
            let result = (|| -> Result<Vec<u8>, String> {
                let name = to_pcwstr(key_name);
                let mut hkey = NCRYPT_KEY_HANDLE(0);
                let open = NCryptOpenKey(prov, &mut hkey, PCWSTR(name.as_ptr()), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0));
                if let Err(open_err) = open {
                    let code = open_err.code().0 as u32;
                    // 只有“密钥确实不存在”时才创建；其他打开失败（权限、TPM 未就绪等）
                    // 不能覆盖已有持久密钥，否则会使用旧 secrets.bin 全部无法解密。
                    if code != NTE_NOT_FOUND.0 as u32 && code != NTE_BAD_KEYSET.0 as u32 {
                        return Err(format!("open key: {open_err}"));
                    }
                    let alg = to_pcwstr("RSA");
                    NCryptCreatePersistedKey(
                        prov, &mut hkey, PCWSTR(alg.as_ptr()), PCWSTR(name.as_ptr()),
                        CERT_KEY_SPEC(0), NCRYPT_FLAGS(0),
                    ).map_err(|e| format!("create key: {e}"))?;
                    let len = 2048u32.to_le_bytes();
                    if let Err(e) = NCryptSetProperty(NCRYPT_HANDLE(hkey.0), NCRYPT_LENGTH_PROPERTY, &len, NCRYPT_FLAGS(0)) {
                        let _ = NCryptFreeObject(NCRYPT_HANDLE(hkey.0));
                        return Err(format!("set length: {e}"));
                    }
                    if let Err(e) = NCryptFinalizeKey(hkey, NCRYPT_FLAGS(0)) {
                        let _ = NCryptFreeObject(NCRYPT_HANDLE(hkey.0));
                        return Err(format!("finalize key: {e}"));
                    }
                }
                let pad = BCRYPT_OAEP_PADDING_INFO { pszAlgId: w!("SHA256"), pbLabel: ptr::null_mut(), cbLabel: 0 };
                let encrypt_result = (|| -> Result<Vec<u8>, String> {
                    let mut needed = 0u32;
                    NCryptEncrypt(hkey, Some(dek), Some(&pad as *const _ as *const c_void), None, &mut needed, NCRYPT_PAD_OAEP_FLAG)
                        .map_err(|e| format!("encrypt size: {e}"))?;
                    let mut out = vec![0u8; needed as usize];
                    let mut written = 0u32;
                    NCryptEncrypt(hkey, Some(dek), Some(&pad as *const _ as *const c_void), Some(&mut out), &mut written, NCRYPT_PAD_OAEP_FLAG)
                        .map_err(|e| format!("encrypt: {e}"))?;
                    out.truncate(written as usize);
                    Ok(out)
                })();
                let _ = NCryptFreeObject(NCRYPT_HANDLE(hkey.0));
                encrypt_result
            })();
            let _ = NCryptFreeObject(NCRYPT_HANDLE(prov.0));
            result
        }
    }

    fn tpm_unprotect_named(blob: &[u8], key_name: &str) -> Result<Vec<u8>, SecretError> {
        unsafe {
            let mut prov = NCRYPT_PROV_HANDLE(0);
            NCryptOpenStorageProvider(&mut prov, w!("Microsoft Platform Crypto Provider"), 0)
                .map_err(|_| SecretError::ForeignMachine)?;
            let name = to_pcwstr(key_name);
            let mut hkey = NCRYPT_KEY_HANDLE(0);
            NCryptOpenKey(prov, &mut hkey, PCWSTR(name.as_ptr()), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0))
                .map_err(|_| SecretError::ForeignMachine)?;
            let pad = BCRYPT_OAEP_PADDING_INFO { pszAlgId: w!("SHA256"), pbLabel: ptr::null_mut(), cbLabel: 0 };
            let mut needed = 0u32;
            let _ = NCryptDecrypt(hkey, Some(blob), Some(&pad as *const _ as *const c_void), None, &mut needed, NCRYPT_PAD_OAEP_FLAG);
            let mut out = vec![0u8; needed as usize];
            let mut written = 0u32;
            NCryptDecrypt(hkey, Some(blob), Some(&pad as *const _ as *const c_void), Some(&mut out), &mut written, NCRYPT_PAD_OAEP_FLAG)
                .map_err(|_| SecretError::ForeignMachine)?;
            out.truncate(written as usize);
            let _ = NCryptFreeObject(NCRYPT_HANDLE(hkey.0));
            let _ = NCryptFreeObject(NCRYPT_HANDLE(prov.0));
            Ok(out)
        }
    }

    fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let inblob = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
            let mut ent = APP_ENTROPY.to_vec();
            let entblob = CRYPT_INTEGER_BLOB { cbData: ent.len() as u32, pbData: ent.as_mut_ptr() };
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(&inblob, PCWSTR::null(), Some(&entblob), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(|e| format!("dpapi protect: {e}"))?;
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut c_void)));
            Ok(v)
        }
    }

    fn dpapi_unprotect(blob: &[u8]) -> Result<Vec<u8>, SecretError> {
        unsafe {
            let mut input = blob.to_vec();
            let inblob = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_mut_ptr() };
            let mut ent = APP_ENTROPY.to_vec();
            let entblob = CRYPT_INTEGER_BLOB { cbData: ent.len() as u32, pbData: ent.as_mut_ptr() };
            let mut out = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(&inblob, None, Some(&entblob), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
                .map_err(|_| SecretError::ForeignMachine)?;
            let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(out.pbData as *mut c_void)));
            Ok(v)
        }
    }

    fn protect_dek_with_key(dek: &[u8], key_name: &str) -> Result<(String, Vec<u8>, Option<String>), String> {
        match tpm_protect_named(dek, key_name) {
            Ok(b) => Ok((SCHEME_TPM.to_string(), b, None)),
            Err(tpm_err) => {
                match dpapi_protect(dek) {
                    Ok(b) => Ok((SCHEME_DPAPI.to_string(), b, Some(tpm_err))),
                    Err(dp_err) => Err(format!("TPM 失败({tpm_err})，DPAPI 也失败({dp_err})")),
                }
            }
        }
    }

    fn unprotect_dek_with_key(scheme: &str, blob: &[u8], key_name: &str) -> Result<Vec<u8>, SecretError> {
        if scheme == SCHEME_TPM { tpm_unprotect_named(blob, key_name) }
        else if scheme == SCHEME_DPAPI { dpapi_unprotect(blob) }
        else { Err(SecretError::Unsupported(format!("未知 scheme: {scheme}"))) }
    }

    pub fn protect_dek_device_detail(dek: &[u8]) -> Result<(String, Vec<u8>, Option<String>), String> {
        protect_dek_with_key(dek, TPM_KEY_NAME)
    }

    pub fn unprotect_dek_device(scheme: &str, blob: &[u8]) -> Result<Vec<u8>, SecretError> {
        unprotect_dek_with_key(scheme, blob, TPM_KEY_NAME)
    }

    pub fn protect_token_dek(dek: &[u8]) -> Result<(String, Vec<u8>, Option<String>), String> {
        protect_dek_with_key(dek, TOKEN_TPM_KEY_NAME)
    }

    pub fn unprotect_token_dek(scheme: &str, blob: &[u8]) -> Result<Vec<u8>, SecretError> {
        unprotect_dek_with_key(scheme, blob, TOKEN_TPM_KEY_NAME)
    }

    pub fn tpm_selftest() -> Result<(), String> {
        tpm_protect(&[0u8; 32]).map(|_| ())?;
        tpm_protect_named(&[0u8; 32], TOKEN_TPM_KEY_NAME).map(|_| ())
    }

    /// 创建（或打开）持久化 TPM 密钥。需要管理员权限的机器上，由提升后的 `--tpm-init` 进程调用。
    pub fn tpm_init_key() -> Result<(), String> {
        tpm_protect(&[0u8; 32]).map(|_| ())?;
        tpm_protect_named(&[0u8; 32], TOKEN_TPM_KEY_NAME).map(|_| ())
    }

    pub fn delete_tpm_key() -> Result<(), String> {
        unsafe {
            let mut prov = NCRYPT_PROV_HANDLE(0);
            NCryptOpenStorageProvider(&mut prov, w!("Microsoft Platform Crypto Provider"), 0)
                .map_err(|e| format!("open provider: {e}"))?;
            let name = to_pcwstr(TPM_KEY_NAME);
            let mut hkey = NCRYPT_KEY_HANDLE(0);
            let result = if NCryptOpenKey(prov, &mut hkey, PCWSTR(name.as_ptr()), CERT_KEY_SPEC(0), NCRYPT_FLAGS(0)).is_ok() {
                NCryptDeleteKey(hkey, 0).map_err(|e| format!("delete key: {e}"))
            } else {
                Ok(())
            };
            let _ = NCryptFreeObject(NCRYPT_HANDLE(prov.0));
            result
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tiku-secrets-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn aes_roundtrip_and_tamper() {
        let key = [7u8; 32];
        let aad = b"meta";
        let msg = b"hello secrets";
        let (nonce, ct) = aes_encrypt(&key, aad, msg).unwrap();
        let pt = aes_decrypt(&key, aad, &nonce, &ct).unwrap();
        assert_eq!(pt, msg);
        let mut bad = ct.clone();
        bad[0] ^= 1;
        assert!(aes_decrypt(&key, aad, &nonce, &bad).is_err());
    }

    #[test]
    fn argon2_deterministic() {
        let salt = b"0123456789abcdef";
        let a = derive_kek("pw", salt).unwrap();
        let b = derive_kek("pw", salt).unwrap();
        let c = derive_kek("other", salt).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn tpm_probe() {
        match tpm_selftest() {
            Ok(_) => eprintln!("[TPM] selftest OK"),
            Err(e) => eprintln!("[TPM] selftest FAILED: {e}"),
        }
    }

    #[test]
    fn device_roundtrip() {
        let dek = [9u8; 32];
        match protect_dek_device_detail(&dek) {
            Ok((scheme, blob, _)) => {
                let back = unprotect_dek_device(&scheme, &blob).unwrap();
                assert_eq!(back, dek);
            }
            Err(e) => panic!("device protect failed (TPM/DPAPI 不可用): {e}"),
        }
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = tmpdir("rt");
        let path = dir.join("secrets.bin");
        let data = StoredSecrets { api_key: "sk-test-AAAABBBB".to_string(), vision_api_key: "vk-test".to_string() };
        let outcome = save(&path, &data, None).expect("save");
        let scheme = outcome.scheme.clone();
        assert!(scheme == SCHEME_TPM || scheme == SCHEME_DPAPI);
        if scheme == SCHEME_DPAPI {
            assert!(outcome.tpm_error.is_some(), "DPAPI fallback must carry a TPM error reason");
        } else {
            assert!(outcome.tpm_error.is_none());
        }
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("sk-test-AAAABBBB"), "envelope must not contain plaintext key");
        let back = load(&path, None).expect("load");
        assert_eq!(back.api_key, "sk-test-AAAABBBB");
        assert_eq!(back.vision_api_key, "vk-test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn passphrase_wrong_and_right() {
        let dir = tmpdir("pw");
        let path = dir.join("secrets.bin");
        let data = StoredSecrets { api_key: "sk-pass-1234".to_string(), vision_api_key: String::new() };
        save(&path, &data, Some("correct horse")).expect("save");
        assert!(matches!(load(&path, Some("wrong")), Err(SecretError::WrongPassphrase)));
        assert!(matches!(load(&path, None), Err(SecretError::Locked)));
        let back = load(&path, Some("correct horse")).expect("load ok");
        assert_eq!(back.api_key, "sk-pass-1234");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_roundtrip_and_tamper() {
        let dir = tmpdir("token");
        let path = dir.join("api-token.bin");
        let token = "token-abc-123456789012345678901234567890";
        let outcome = save_token(&path, token).expect("save token");
        assert!(outcome.scheme == SCHEME_TPM || outcome.scheme == SCHEME_DPAPI);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(token), "token envelope must not contain plaintext token");
        assert_eq!(load_token(&path).unwrap(), token);

        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let mut ct = B64.decode(v["ciphertext"].as_str().unwrap()).unwrap();
        ct[0] ^= 1;
        v["ciphertext"] = serde_json::Value::String(B64.encode(ct));
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        assert!(matches!(load_token(&path), Err(SecretError::Corrupt(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
