//! Isolated minimal FFI wrappers required by desktop OS APIs (12 §7: no `unsafe` outside `ffi`).

#![allow(unsafe_code)]

/// Opens a validated URL or local `.html`/`.htm` path on Windows via `ShellExecuteW` without
/// invoking `cmd.exe` or any shell command interpreter (D3).
#[cfg(target_os = "windows")]
pub(crate) fn shell_execute_open(target: &str) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    let op: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `op` and `file` are NUL-terminated UTF-16 buffers valid for the entire synchronous
    // Win32 `ShellExecuteW` call; all unused pointers are null as permitted by the Win32 API.
    let rc = unsafe {
        ShellExecuteW(
            null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {rc}"))
    }
}

/// Android JNI glue: app-private `filesDir`, hardware-backed `AndroidKeyStore` AES-256-GCM
/// wrapping store for [`crate::keystore::DeviceKeyStore`], and `ACTION_VIEW` URL launcher.
///
/// Relies on `nsh-platform-android` having initialized `ndk-context` with the process `JavaVM`
/// and application `Context` before the Rust root mounts.
#[cfg(target_os = "android")]
mod android_jni {
    use std::any::Any;
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use jni::JNIEnv;
    use jni::JavaVM;
    use jni::objects::{JByteArray, JObject, JString, JValue};
    use keyring_core::api::{Credential, CredentialApi, CredentialPersistence, CredentialStoreApi};
    use keyring_core::{CredentialStore, Entry, Error as KeyringError};
    use sha2::{Digest as _, Sha256};

    const KEYSTORE_PROVIDER: &str = "AndroidKeyStore";
    const MASTER_KEY_ALIAS: &str = "com.untread.app.device_key.master.v1";
    const CIPHER_TRANSFORMATION: &str = "AES/GCM/NoPadding";
    const PURPOSE_ENCRYPT_DECRYPT: i32 = 1 | 2; // KeyProperties.PURPOSE_ENCRYPT | PURPOSE_DECRYPT
    const CIPHER_ENCRYPT_MODE: i32 = 1;
    const CIPHER_DECRYPT_MODE: i32 = 2;
    const GCM_TAG_BITS: i32 = 128;
    const BLOB_VERSION_V1: u8 = 1;
    const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;

    fn with_android_env<T>(
        f: impl FnOnce(&mut JNIEnv<'_>, &JObject<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let ctx = ndk_context::android_context();
        let vm_ptr = ctx.vm();
        let ctx_ptr = ctx.context();
        if vm_ptr.is_null() || ctx_ptr.is_null() {
            return Err("Android ndk-context 未初始化".to_owned());
        }
        // SAFETY: `nsh-platform-android` initializes `ndk-context` once with the process-lifetime
        // `JavaVM` pointer before any Rust app code executes.
        let vm = unsafe { JavaVM::from_raw(vm_ptr.cast()) }
            .map_err(|e| format!("获取 Android JavaVM 失败：{e}"))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|e| format!("附加 Android JNI 线程失败：{e}"))?;
        // SAFETY: `nsh-platform-android` stores a process-lifetime global ref to the Application
        // `Context` in `ndk-context`; we borrow it only for the duration of `f` without deleting it.
        let app_ctx = unsafe { JObject::from_raw(ctx_ptr.cast()) };
        let result = f(&mut env, &app_ctx);
        // Prevent `JObject` drop from releasing the process-global Application Context reference.
        std::mem::forget(app_ctx);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        result
    }

    fn jni_err(env: &mut JNIEnv<'_>, stage: &str, err: jni::errors::Error) -> String {
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
        format!("{stage}：{err}")
    }

    pub(crate) fn app_files_dir() -> Option<PathBuf> {
        with_android_env(|env, app_ctx| {
            let file_obj = env
                .call_method(app_ctx, "getFilesDir", "()Ljava/io/File;", &[])
                .map_err(|e| jni_err(env, "getFilesDir 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "getFilesDir 返回值无效", e))?;
            if file_obj.is_null() {
                return Err("getFilesDir 返回 null".to_owned());
            }
            let path_obj = env
                .call_method(&file_obj, "getAbsolutePath", "()Ljava/lang/String;", &[])
                .map_err(|e| jni_err(env, "getAbsolutePath 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "getAbsolutePath 返回值无效", e))?;
            let path_str: String = env
                .get_string(&JString::from(path_obj))
                .map_err(|e| jni_err(env, "读取路径字符串失败", e))?
                .into();
            if path_str.is_empty() {
                return Err("filesDir 为空".to_owned());
            }
            Ok(PathBuf::from(path_str))
        })
        .ok()
    }

    pub(crate) fn open_url(url: &str) -> Result<(), String> {
        with_android_env(|env, app_ctx| {
            let url_j = env
                .new_string(url)
                .map_err(|e| jni_err(env, "构造 URL 字符串失败", e))?;
            let uri = env
                .call_static_method(
                    "android/net/Uri",
                    "parse",
                    "(Ljava/lang/String;)Landroid/net/Uri;",
                    &[JValue::Object(&url_j)],
                )
                .map_err(|e| jni_err(env, "Uri.parse 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Uri.parse 返回值无效", e))?;
            let action = env
                .new_string("android.intent.action.VIEW")
                .map_err(|e| jni_err(env, "构造 ACTION_VIEW 失败", e))?;
            let intent = env
                .new_object(
                    "android/content/Intent",
                    "(Ljava/lang/String;Landroid/net/Uri;)V",
                    &[JValue::Object(&action), JValue::Object(&uri)],
                )
                .map_err(|e| jni_err(env, "构造 Intent 失败", e))?;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
            )
            .map_err(|e| jni_err(env, "Intent.addFlags 失败", e))?;
            env.call_method(
                app_ctx,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )
            .map_err(|e| jni_err(env, "startActivity 失败", e))?;
            Ok(())
        })
    }

    fn get_or_create_master_key<'a>(env: &mut JNIEnv<'a>) -> Result<JObject<'a>, String> {
        let provider = env
            .new_string(KEYSTORE_PROVIDER)
            .map_err(|e| jni_err(env, "构造 KeyStore 名称失败", e))?;
        let ks = env
            .call_static_method(
                "java/security/KeyStore",
                "getInstance",
                "(Ljava/lang/String;)Ljava/security/KeyStore;",
                &[JValue::Object(&provider)],
            )
            .map_err(|e| jni_err(env, "KeyStore.getInstance 失败", e))?
            .l()
            .map_err(|e| jni_err(env, "KeyStore.getInstance 返回值无效", e))?;
        let null_obj = JObject::null();
        env.call_method(
            &ks,
            "load",
            "(Ljava/security/KeyStore$LoadStoreParameter;)V",
            &[JValue::Object(&null_obj)],
        )
        .map_err(|e| jni_err(env, "KeyStore.load 失败", e))?;

        let alias = env
            .new_string(MASTER_KEY_ALIAS)
            .map_err(|e| jni_err(env, "构造密钥别名失败", e))?;
        let exists = env
            .call_method(
                &ks,
                "containsAlias",
                "(Ljava/lang/String;)Z",
                &[JValue::Object(&alias)],
            )
            .map_err(|e| jni_err(env, "KeyStore.containsAlias 失败", e))?
            .z()
            .map_err(|e| jni_err(env, "containsAlias 返回值无效", e))?;

        if !exists {
            let alg = env
                .new_string("AES")
                .map_err(|e| jni_err(env, "构造 AES 名称失败", e))?;
            let key_gen = env
                .call_static_method(
                    "javax/crypto/KeyGenerator",
                    "getInstance",
                    "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
                    &[JValue::Object(&alg), JValue::Object(&provider)],
                )
                .map_err(|e| jni_err(env, "KeyGenerator.getInstance 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "KeyGenerator.getInstance 返回值无效", e))?;

            let builder = env
                .new_object(
                    "android/security/keystore/KeyGenParameterSpec$Builder",
                    "(Ljava/lang/String;I)V",
                    &[
                        JValue::Object(&alias),
                        JValue::Int(PURPOSE_ENCRYPT_DECRYPT),
                    ],
                )
                .map_err(|e| jni_err(env, "KeyGenParameterSpec.Builder 失败", e))?;

            let string_cls = env
                .find_class("java/lang/String")
                .map_err(|e| jni_err(env, "查找 java/lang/String 失败", e))?;
            let gcm = env
                .new_string("GCM")
                .map_err(|e| jni_err(env, "构造 GCM 失败", e))?;
            let block_modes = env
                .new_object_array(1, &string_cls, &gcm)
                .map_err(|e| jni_err(env, "构造 blockModes 数组失败", e))?;
            env.call_method(
                &builder,
                "setBlockModes",
                "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
                &[JValue::Object(&block_modes)],
            )
            .map_err(|e| jni_err(env, "setBlockModes 失败", e))?;

            let nopad = env
                .new_string("NoPadding")
                .map_err(|e| jni_err(env, "构造 NoPadding 失败", e))?;
            let paddings = env
                .new_object_array(1, &string_cls, &nopad)
                .map_err(|e| jni_err(env, "构造 paddings 数组失败", e))?;
            env.call_method(
                &builder,
                "setEncryptionPaddings",
                "([Ljava/lang/String;)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
                &[JValue::Object(&paddings)],
            )
            .map_err(|e| jni_err(env, "setEncryptionPaddings 失败", e))?;

            env.call_method(
                &builder,
                "setKeySize",
                "(I)Landroid/security/keystore/KeyGenParameterSpec$Builder;",
                &[JValue::Int(256)],
            )
            .map_err(|e| jni_err(env, "setKeySize 失败", e))?;

            let spec = env
                .call_method(
                    &builder,
                    "build",
                    "()Landroid/security/keystore/KeyGenParameterSpec;",
                    &[],
                )
                .map_err(|e| jni_err(env, "KeyGenParameterSpec.build 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "build 返回值无效", e))?;

            env.call_method(
                &key_gen,
                "init",
                "(Ljava/security/spec/AlgorithmParameterSpec;)V",
                &[JValue::Object(&spec)],
            )
            .map_err(|e| jni_err(env, "KeyGenerator.init 失败", e))?;
            env.call_method(&key_gen, "generateKey", "()Ljavax/crypto/SecretKey;", &[])
                .map_err(|e| jni_err(env, "KeyGenerator.generateKey 失败", e))?;
        }

        let key = env
            .call_method(
                &ks,
                "getKey",
                "(Ljava/lang/String;[C)Ljava/security/Key;",
                &[JValue::Object(&alias), JValue::Object(&null_obj)],
            )
            .map_err(|e| jni_err(env, "KeyStore.getKey 失败", e))?
            .l()
            .map_err(|e| jni_err(env, "KeyStore.getKey 返回值无效", e))?;
        if key.is_null() {
            return Err("AndroidKeyStore 未返回主密钥".to_owned());
        }
        Ok(key)
    }

    fn encrypt_with_keystore(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        with_android_env(|env, _| {
            let key = get_or_create_master_key(env)?;
            let xform = env
                .new_string(CIPHER_TRANSFORMATION)
                .map_err(|e| jni_err(env, "构造 Cipher 算法名失败", e))?;
            let cipher = env
                .call_static_method(
                    "javax/crypto/Cipher",
                    "getInstance",
                    "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
                    &[JValue::Object(&xform)],
                )
                .map_err(|e| jni_err(env, "Cipher.getInstance 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Cipher.getInstance 返回值无效", e))?;
            env.call_method(
                &cipher,
                "init",
                "(ILjava/security/Key;)V",
                &[JValue::Int(CIPHER_ENCRYPT_MODE), JValue::Object(&key)],
            )
            .map_err(|e| jni_err(env, "Cipher.init(ENCRYPT) 失败", e))?;

            let pt_arr = env
                .byte_array_from_slice(plaintext)
                .map_err(|e| jni_err(env, "构造明文字节数组失败", e))?;
            let ct_obj = env
                .call_method(&cipher, "doFinal", "([B)[B", &[JValue::Object(&pt_arr)])
                .map_err(|e| jni_err(env, "Cipher.doFinal(ENCRYPT) 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Cipher.doFinal 返回值无效", e))?;
            let iv_obj = env
                .call_method(&cipher, "getIV", "()[B", &[])
                .map_err(|e| jni_err(env, "Cipher.getIV 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Cipher.getIV 返回值无效", e))?;

            let iv = env
                .convert_byte_array(JByteArray::from(iv_obj))
                .map_err(|e| jni_err(env, "读取 IV 字节失败", e))?;
            let ct = env
                .convert_byte_array(JByteArray::from(ct_obj))
                .map_err(|e| jni_err(env, "读取密文字节失败", e))?;
            if iv.is_empty() || iv.len() > 255 {
                return Err(format!("非法 GCM IV 长度：{}", iv.len()));
            }
            let mut out = Vec::with_capacity(2 + iv.len() + ct.len());
            out.push(BLOB_VERSION_V1);
            out.push(iv.len() as u8);
            out.extend_from_slice(&iv);
            out.extend_from_slice(&ct);
            Ok(out)
        })
    }

    fn decrypt_with_keystore(blob: &[u8]) -> Result<Vec<u8>, String> {
        if blob.len() < 3 || blob[0] != BLOB_VERSION_V1 {
            return Err("密钥密文格式非法或版本不支持".to_owned());
        }
        let iv_len = blob[1] as usize;
        if iv_len == 0 || blob.len() <= 2 + iv_len {
            return Err("密钥密文 IV 长度非法".to_owned());
        }
        let iv_bytes = &blob[2..2 + iv_len];
        let ct_bytes = &blob[2 + iv_len..];

        with_android_env(|env, _| {
            let key = get_or_create_master_key(env)?;
            let xform = env
                .new_string(CIPHER_TRANSFORMATION)
                .map_err(|e| jni_err(env, "构造 Cipher 算法名失败", e))?;
            let cipher = env
                .call_static_method(
                    "javax/crypto/Cipher",
                    "getInstance",
                    "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
                    &[JValue::Object(&xform)],
                )
                .map_err(|e| jni_err(env, "Cipher.getInstance 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Cipher.getInstance 返回值无效", e))?;
            let iv_arr = env
                .byte_array_from_slice(iv_bytes)
                .map_err(|e| jni_err(env, "构造 IV 数组失败", e))?;
            let gcm_spec = env
                .new_object(
                    "javax/crypto/spec/GCMParameterSpec",
                    "(I[B)V",
                    &[JValue::Int(GCM_TAG_BITS), JValue::Object(&iv_arr)],
                )
                .map_err(|e| jni_err(env, "构造 GCMParameterSpec 失败", e))?;
            env.call_method(
                &cipher,
                "init",
                "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
                &[
                    JValue::Int(CIPHER_DECRYPT_MODE),
                    JValue::Object(&key),
                    JValue::Object(&gcm_spec),
                ],
            )
            .map_err(|e| jni_err(env, "Cipher.init(DECRYPT) 失败", e))?;

            let ct_arr = env
                .byte_array_from_slice(ct_bytes)
                .map_err(|e| jni_err(env, "构造密文数组失败", e))?;
            let pt_obj = env
                .call_method(&cipher, "doFinal", "([B)[B", &[JValue::Object(&ct_arr)])
                .map_err(|e| jni_err(env, "Cipher.doFinal(DECRYPT) 失败", e))?
                .l()
                .map_err(|e| jni_err(env, "Cipher.doFinal 返回值无效", e))?;
            env.convert_byte_array(JByteArray::from(pt_obj))
                .map_err(|e| jni_err(env, "读取解密结果失败", e))
        })
    }

    fn slot_file_path(dir: &Path, service: &str, user: &str) -> PathBuf {
        let mut h = Sha256::new();
        h.update(service.as_bytes());
        h.update([0u8]);
        h.update(user.as_bytes());
        let digest = h.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        dir.join(format!("{hex}.bin"))
    }

    #[derive(Debug)]
    struct AndroidKeystoreStore {
        dir: PathBuf,
        lock: Arc<Mutex<()>>,
    }

    #[derive(Debug)]
    struct AndroidKeystoreCredential {
        dir: PathBuf,
        service: String,
        user: String,
        lock: Arc<Mutex<()>>,
    }

    impl CredentialApi for AndroidKeystoreCredential {
        fn set_secret(&self, secret: &[u8]) -> keyring_core::Result<()> {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let wrapped = encrypt_with_keystore(secret)
                .map_err(|e| KeyringError::PlatformFailure(e.into()))?;
            std::fs::create_dir_all(&self.dir)
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e)))?;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e)))?;
            let path = slot_file_path(&self.dir, &self.service, &self.user);
            let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e)))?;
            tmp.write_all(&wrapped)
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e)))?;
            tmp.as_file()
                .sync_all()
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e)))?;
            tmp.persist(&path)
                .map_err(|e| KeyringError::PlatformFailure(Box::new(e.error)))?;
            Ok(())
        }

        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let path = slot_file_path(&self.dir, &self.service, &self.user);
            let blob = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(KeyringError::NoEntry);
                }
                Err(e) => return Err(KeyringError::PlatformFailure(Box::new(e))),
            };
            decrypt_with_keystore(&blob).map_err(|e| KeyringError::PlatformFailure(e.into()))
        }

        fn delete_credential(&self) -> keyring_core::Result<()> {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let path = slot_file_path(&self.dir, &self.service, &self.user);
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(KeyringError::NoEntry),
                Err(e) => Err(KeyringError::PlatformFailure(Box::new(e))),
            }
        }

        fn get_credential(&self) -> keyring_core::Result<Option<Arc<Credential>>> {
            let path = slot_file_path(&self.dir, &self.service, &self.user);
            if path.is_file() {
                Ok(None)
            } else {
                Err(KeyringError::NoEntry)
            }
        }

        fn get_specifiers(&self) -> Option<(String, String)> {
            Some((self.service.clone(), self.user.clone()))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl CredentialStoreApi for AndroidKeystoreStore {
        fn vendor(&self) -> String {
            "UnTread AndroidKeyStore (AES-256-GCM hardware-backed)".to_owned()
        }

        fn id(&self) -> String {
            "com.untread.android-keystore.v1".to_owned()
        }

        fn build(
            &self,
            service: &str,
            user: &str,
            _modifiers: Option<&HashMap<&str, &str>>,
        ) -> keyring_core::Result<Entry> {
            let cred: Arc<Credential> = Arc::new(AndroidKeystoreCredential {
                dir: self.dir.clone(),
                service: service.to_owned(),
                user: user.to_owned(),
                lock: Arc::clone(&self.lock),
            });
            Ok(Entry::new_with_credential(cred))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn persistence(&self) -> CredentialPersistence {
            CredentialPersistence::UntilDelete
        }
    }

    pub(crate) fn open_store() -> Result<Arc<CredentialStore>, String> {
        let base = app_files_dir().ok_or_else(|| "无法获取 Android 应用私有目录".to_owned())?;
        // Verify AndroidKeyStore is reachable up front so DeviceKeyStore fails closed if unavailable.
        with_android_env(|env, _| {
            let _ = get_or_create_master_key(env)?;
            Ok(())
        })?;
        let dir = base.join("untread").join("keystore");
        Ok(Arc::new(AndroidKeystoreStore {
            dir,
            lock: Arc::new(Mutex::new(())),
        }))
    }
}

#[cfg(target_os = "android")]
pub(crate) fn android_app_files_dir() -> Option<std::path::PathBuf> {
    android_jni::app_files_dir()
}

#[cfg(target_os = "android")]
pub(crate) fn android_open_url(url: &str) -> Result<(), String> {
    android_jni::open_url(url)
}

#[cfg(target_os = "android")]
pub(crate) fn open_android_keystore_store()
-> Result<std::sync::Arc<keyring_core::CredentialStore>, String> {
    android_jni::open_store()
}
