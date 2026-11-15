use std::path::{Path, PathBuf};

pub fn open_default(path: &Path) -> Result<(), String> {
    open_with_chooser(path)
}

pub fn open_with_chooser(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        android_view(path)
    }
    #[cfg(target_os = "ios")]
    {
        ios_open(path)
    }
}

pub fn pick_file() -> Option<PathBuf> {
    rfd::FileDialog::new().pick_file()
}

pub fn pick_folder() -> Option<PathBuf> {
    rfd::FileDialog::new().pick_folder()
}

#[cfg(target_os = "android")]
fn android_view(path: &Path) -> Result<(), String> {
    use jni::objects::{JObject, JValue};
    use jni::JNIEnv;

    let context = ndk_context::android_context();
    let vm = unsafe {
        jni::JavaVM::from_raw(context.vm_as_ptr() as *mut jni::sys::JavaVM)
            .map_err(|err| err.to_string())?
    };
    let mut env = vm
        .attach_current_thread()
        .map_err(|err| err.to_string())?;
    let activity = unsafe { JObject::from_raw(context.context_as_ptr() as jni::sys::jobject) };
    let uri = format!("file://{}", path.display());
    let action = env
        .new_string("android.intent.action.VIEW")
        .map_err(|err| err.to_string())?;
    let uri_string = env.new_string(uri).map_err(|err| err.to_string())?;
    let parsed = env
        .call_static_method(
            "android/net/Uri",
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&uri_string)],
        )
        .map_err(|err| err.to_string())?
        .l()
        .map_err(|err| err.to_string())?;
    let intent = env
        .new_object("android/content/Intent", "(Ljava/lang/String;)V", &[
            JValue::Object(&action),
        ])
        .map_err(|err| err.to_string())?;
    env.call_method(
        &intent,
        "setData",
        "(Landroid/net/Uri;)Landroid/content/Intent;",
        &[JValue::Object(&parsed)],
    )
    .map_err(|err| err.to_string())?;
    env.call_method(
        &intent,
        "addFlags",
        "(I)Landroid/content/Intent;",
        &[JValue::Int(1)],
    )
    .map_err(|err| err.to_string())?;
    let chooser_title = env.new_string("打开方式").map_err(|err| err.to_string())?;
    let chooser = env
        .call_static_method(
            "android/content/Intent",
            "createChooser",
            "(Landroid/content/Intent;Ljava/lang/CharSequence;)Landroid/content/Intent;",
            &[
                JValue::Object(&intent),
                JValue::Object(&chooser_title),
            ],
        )
        .map_err(|err| err.to_string())?
        .l()
        .map_err(|err| err.to_string())?;
    env.call_method(
        &activity,
        "startActivity",
        "(Landroid/content/Intent;)V",
        &[JValue::Object(&chooser)],
    )
    .map_err(|err| err.to_string())?;
    let _ = env;
    Ok(())
}

#[cfg(target_os = "ios")]
fn ios_open(path: &Path) -> Result<(), String> {
    use objc::runtime::{Class, Object};
    use objc::{msg_send, sel, sel_impl};

    let url = std::ffi::CString::new(format!("file://{}", path.display())).map_err(|err| err.to_string())?;
    unsafe {
        let nsstring = Class::get("NSString").ok_or("NSString is unavailable")?;
        let text: *mut Object = msg_send![nsstring, stringWithUTF8String: url.as_ptr()];
        let nsurl = Class::get("NSURL").ok_or("NSURL is unavailable")?;
        let file_url: *mut Object = msg_send![nsurl, URLWithString: text];
        let app_class = Class::get("UIApplication").ok_or("UIApplication is unavailable")?;
        let app: *mut Object = msg_send![app_class, sharedApplication];
        let opened: bool = msg_send![app, openURL: file_url];
        let _ = sel!(openURL:);
        if !opened {
            return Err("iOS refused to open the file".into());
        }
    }
    Ok(())
}
