//! Installer and uninstaller for the hub (per user) and the client (service, needs admin).
//! `/S` runs without questions, `/DIR=folder` and `/STARTUP=0` or `1` choose what the
//! questions would, `--uninstall` removes. Updates also give `/WAIT=process id`, to let the
//! running hub finish first, and `/RUN=open` or `background`, to start it again afterwards.
#![windows_subsystem = "windows"]
use anyhow::{bail, ensure, Context, Result};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Services::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.bin"));
const CLIENT: bool = matches!(env!("CH_KIND").as_bytes(), b"client");
/// CH_NAME: another name while building gives an installer that can be tried beside the real one.
const NAME: &str = match option_env!("CH_NAME") {
    Some(n) => n,
    None if CLIENT => "OneDesk Client",
    None => "OneDesk",
};
/// What it was called before. Installing replaces that one and keeps its pairings.
const OLD_NAME: &str = match option_env!("CH_OLD_NAME") {
    Some(n) => n,
    None if CLIENT => "Control Hub Client",
    None => "Control Hub",
};
const OLD_EXE: &str = if CLIENT { "controlhub-client.exe" } else { "controlhub.exe" };
const OLD_SERVICE: PCWSTR = w!("ControlHubClient");
const EXE: &str = if CLIENT { "onedesk-client.exe" } else { "onedesk.exe" };
const SERVICE: PCWSTR = w!("OneDeskClient");
const NO_WINDOW: u32 = 0x0800_0000;

fn ask(t: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(t), &HSTRING::from(NAME), style | MB_SETFOREGROUND) }
}

fn env(k: &str) -> Result<PathBuf> {
    std::env::var_os(k).map(PathBuf::from).with_context(|| format!("{k} is not set"))
}

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");

fn root() -> HKEY {
    if CLIENT { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER }
}

/// Where it is installed now, under its present or old name.
fn installed(name: &str) -> Option<PathBuf> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    let k = HSTRING::from(reg_key(name).split_once('\\')?.1);
    unsafe { RegGetValueW(root(), &k, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)).ok().ok()? };
    let s = String::from_utf16_lossy(&b).split('\0').next()?.to_string();
    (!s.is_empty()).then(|| s.into())
}

fn default_dir() -> Result<PathBuf> {
    Ok(if CLIENT { env("ProgramFiles")?.join(NAME) } else { env("LOCALAPPDATA")?.join("Programs").join("OneDesk") })
}

/// Refuses places that would be unsafe or can't work.
fn check(d: &Path) -> Result<()> {
    let s = d.to_string_lossy();
    ensure!(d.is_absolute() && !s.starts_with(r"\\") && !s.contains(['%', '"', '&', '^', '\'']), "Choose a folder on a drive of this computer, without the characters % \" & ^ ' in its name.");
    ensure!(d.parent().is_some(), "Choose a folder, not a whole drive.");
    if CLIENT {
        // The client runs with full rights. Deeper folders could be moved aside by any
        // program and replaced with something else that would then get those rights.
        let p = d.parent().unwrap();
        ensure!(
            p.parent().is_none() || p == env("ProgramFiles")?,
            "The client controls the sign-in screen, so it needs a protected folder: directly on a drive, such as D:\\{NAME}, or in Program Files."
        );
    }
    Ok(())
}

/// The folder picker. The program gets a folder of its own inside the chosen one.
fn pick(now: &Path) -> Result<Option<PathBuf>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let f: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        f.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        f.SetTitle(&HSTRING::from(format!("Where should {NAME} go?")))?;
        if let Some(i) = now.ancestors().find(|a| a.is_dir()).and_then(|a| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(a.as_os_str()), None).ok()) {
            let _ = f.SetFolder(&i);
        }
        if f.Show(None).is_err() {
            return Ok(None);
        }
        let p = f.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let d = PathBuf::from(p.to_string()?);
        CoTaskMemFree(Some(p.0 as _));
        Ok(Some(if d.file_name().is_some_and(|n| n.eq_ignore_ascii_case(NAME)) { d } else { d.join(NAME) }))
    }
}

/// Asks where to install and whether to start by itself. None: cancelled.
fn questions(mut d: PathBuf, mut startup: bool) -> Result<Option<(PathBuf, bool)>> {
    loop {
        let head = HSTRING::from(if CLIENT { "Install OneDesk Client on this laptop?" } else { "Install OneDesk on this PC?" });
        let text = HSTRING::from(if CLIENT {
            "PCs you pair with it can then see and control this laptop, including the sign-in screen. It accepts connections from the local network only."
        } else {
            "It finds your laptops on the local network and controls them from here."
        });
        let go = HSTRING::from(format!("Install\n{}", d.display()));
        let check_text = if CLIENT { w!("Start with Windows") } else { w!("Start in the background when I sign in") };
        let buttons = [TASKDIALOG_BUTTON { nButtonID: 101, pszButtonText: PCWSTR(go.as_ptr()) }, TASKDIALOG_BUTTON { nButtonID: 102, pszButtonText: w!("Choose another folder") }];
        let title = HSTRING::from(NAME);
        let (mut b, mut on) = (0, windows::core::BOOL::default());
        unsafe {
            let mut c = TASKDIALOGCONFIG {
                cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
                dwFlags: TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_SIZE_TO_CONTENT | if startup { TDF_VERIFICATION_FLAG_CHECKED } else { TASKDIALOG_FLAGS(0) },
                dwCommonButtons: TDCBF_CANCEL_BUTTON,
                pszWindowTitle: PCWSTR(title.as_ptr()),
                pszMainInstruction: PCWSTR(head.as_ptr()),
                pszContent: PCWSTR(text.as_ptr()),
                cButtons: 2,
                pButtons: buttons.as_ptr(),
                nDefaultButton: 101,
                pszVerificationText: check_text,
                ..Default::default()
            };
            c.hInstance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
            c.Anonymous1.pszMainIcon = PCWSTR(1 as _);
            TaskDialogIndirect(&c, Some(&mut b), None, Some(&mut on))?;
        }
        startup = on.as_bool();
        match b {
            101 => return Ok(Some((d, startup))),
            102 => {
                if let Some(n) = pick(&d)? {
                    match check(&n) {
                        Ok(()) => d = n,
                        Err(e) => drop(ask(&format!("{e:#}"), MB_ICONWARNING)),
                    }
                }
            }
            _ => return Ok(None),
        }
    }
}

fn shortcut(name: &str) -> Result<PathBuf> {
    let base = env(if CLIENT { "ProgramData" } else { "APPDATA" })?;
    Ok(base.join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{name}.lnk")))
}

/// Runs a Windows tool by its full path, so nothing planted elsewhere can take its place.
fn tool(exe: &str, args: &[&str]) -> Result<bool> {
    let p = env("SystemRoot")?.join("System32").join(exe);
    Ok(Command::new(p).args(args).creation_flags(NO_WINDOW).status()?.success())
}

fn reg_key(name: &str) -> String {
    format!(r"{}\Software\Microsoft\Windows\CurrentVersion\Uninstall\{}", if CLIENT { "HKLM" } else { "HKCU" }, name.replace(' ', ""))
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let has = |s: &str| a.iter().any(|x| x.eq_ignore_ascii_case(s));
    let quiet = has("/S");
    let r = if has("--uninstall") { uninstall(quiet, &a) } else { install(quiet, &a) };
    if let Err(e) = r {
        if !quiet {
            ask(&format!("{e:#}"), MB_ICONERROR);
        }
        std::process::exit(1);
    }
}

/// The client needs administrator rights; asks Windows for them once. True: continue here.
fn elevated(args: &[String], more: &str) -> Result<bool> {
    if !CLIENT || unsafe { IsUserAnAdmin().as_bool() } {
        return Ok(true);
    }
    ensure!(!args.iter().any(|a| a == "--admin"), "Administrator rights are needed.");
    let known: Vec<&str> = args.iter().map(|a| a.as_str()).filter(|a| a.eq_ignore_ascii_case("/S") || a.eq_ignore_ascii_case("--uninstall")).collect();
    let p = format!("{} {more} --admin", known.join(" "));
    unsafe {
        let r = ShellExecuteW(None, w!("runas"), &HSTRING::from(std::env::current_exe()?.as_os_str()), &HSTRING::from(p), None, SW_SHOWNORMAL);
        ensure!(r.0 as isize > 32, "Administrator rights are needed to install the client.");
    }
    Ok(false)
}

/// Ends running copies of the installed program only.
fn stop_running(exe: &Path) {
    let p = exe.display().to_string().replace('\'', "''");
    let s = format!("Get-Process | Where-Object {{ $_.Path -eq '{p}' }} | Stop-Process -Force");
    let _ = tool(r"WindowsPowerShell\v1.0\powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", &s]);
}

fn install(quiet: bool, args: &[String]) -> Result<()> {
    ensure!(!PAYLOAD.is_empty(), "This installer was built without a program inside.");
    let given = |k: &str| args.iter().find(|a| a.get(..k.len()).is_some_and(|x| x.eq_ignore_ascii_case(k))).map(|a| a[k.len()..].to_string());
    let old = installed(NAME);
    let renamed = installed(OLD_NAME).filter(|p| p.parent().is_some());
    let mut d = match given("/DIR=") {
        Some(d) => PathBuf::from(d.trim_end_matches('\\')),
        None => match (&old, &renamed) {
            (Some(o), _) => o.clone(),
            (None, Some(r)) => r.with_file_name(if CLIENT { NAME.into() } else { NAME.replace(' ', "") }),
            _ => default_dir()?,
        },
    };
    // The client is of little use when it is not running, the hub is fine without.
    let had = [NAME, OLD_NAME].iter().any(|n| unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(n.replace(' ', "")), RRF_RT_REG_SZ, None, None, None).is_ok() });
    let kept = if CLIENT { starts_itself().unwrap_or(true) } else { had };
    let mut startup = given("/STARTUP=").map_or(kept, |s| s != "0");
    if !quiet && !args.iter().any(|a| a == "--admin") {
        match questions(d, startup)? {
            Some(q) => (d, startup) = q,
            None => return Ok(()),
        }
    }
    check(&d)?;
    if !elevated(args, &format!("\"/DIR={}\" /STARTUP={}", d.display(), startup as u8))? {
        return Ok(());
    }
    let exe = d.join(EXE);
    let same = old.as_ref().is_some_and(|o| *o == d);
    if CLIENT {
        // Nothing may be waiting there for a program with full rights.
        if let Ok(m) = std::fs::symlink_metadata(&d) {
            use std::os::windows::fs::MetadataExt;
            ensure!(m.is_dir() && m.file_attributes() & 0x400 == 0, "{} is not an ordinary folder.", d.display());
        }
        std::fs::create_dir_all(&d)?;
        protect(&d, true)?;
        let foreign = std::fs::read_dir(&d)?.flatten().any(|e| !same || (e.file_name() != EXE && e.file_name() != "uninstall.exe" && e.file_name() != "onedesk.part"));
        ensure!(!foreign, "{} already has something in it. Choose another folder, or empty it.", d.display());
    }
    std::fs::create_dir_all(&d).with_context(|| format!("Can't create {}", d.display()))?;
    if let Some(p) = given("/WAIT=").and_then(|p| p.parse().ok()) {
        wait(p);
    }
    let r = replace(quiet, &d, old, renamed, startup);
    if CLIENT && r.is_err() {
        // Better the old version than none at all.
        start_again();
    }
    if let Some(m) = given("/RUN=").filter(|_| !CLIENT) {
        let _ = Command::new(&exe).args((m == "background").then_some("--background")).spawn();
    }
    r
}

/// Gives a process time to end by itself.
fn wait(id: u32) {
    use windows::Win32::System::Threading::*;
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, id) {
            WaitForSingleObject(p, 15_000);
            let _ = CloseHandle(p);
        }
    }
}

fn start_again() {
    unsafe {
        if let Ok(m) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) {
            if let Ok(s) = OpenServiceW(m, SERVICE, SERVICE_START) {
                let _ = StartServiceW(s, None);
                let _ = CloseServiceHandle(s);
            }
            let _ = CloseServiceHandle(m);
        }
    }
}

/// Whether the installed service starts with Windows.
fn starts_itself() -> Option<bool> {
    unsafe {
        let m = OpenSCManagerW(None, None, SC_MANAGER_CONNECT).ok()?;
        let r = OpenServiceW(m, SERVICE, SERVICE_QUERY_CONFIG).ok().and_then(|s| {
            let mut b = [0u64; 1024];
            let mut n = 0;
            let q = b.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
            let r = QueryServiceConfigW(s, Some(q), size_of_val(&b) as u32, &mut n).ok().map(|_| (*q).dwStartType == SERVICE_AUTO_START);
            let _ = CloseServiceHandle(s);
            r
        });
        let _ = CloseServiceHandle(m);
        r
    }
}

/// The installation itself, once everything is decided.
fn replace(quiet: bool, d: &Path, old: Option<PathBuf>, renamed: Option<PathBuf>, startup: bool) -> Result<()> {
    let exe = d.join(EXE);
    let fresh = if CLIENT { !stop_service(SERVICE)? } else { false };
    let inherit = CLIENT && stop_service(OLD_SERVICE)?;
    stop_running(&exe);
    if let Some(o) = &old {
        stop_running(&o.join(EXE));
    }
    if let Some(o) = &renamed {
        stop_running(&o.join(OLD_EXE));
    }
    // Written beside it first, so that a full disk does not leave half a program.
    let part = d.join("onedesk.part");
    if let Err(e) = std::fs::write(&part, PAYLOAD) {
        let _ = std::fs::remove_file(&part);
        return Err(e).with_context(|| format!("Can't write to {}", d.display()));
    }
    let mut r = Ok(());
    for _ in 0..20 {
        r = std::fs::rename(&part, &exe);
        if r.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r.with_context(|| format!("Can't write {}", exe.display()))?;
    let un = d.join("uninstall.exe");
    let me = std::env::current_exe()?;
    if me != un {
        std::fs::copy(me, &un)?;
    }
    if CLIENT {
        protect_data(fresh, inherit)?;
        firewall(NAME, Some(&exe))?;
        create_service(&exe, startup)?;
    }
    if !CLIENT {
        run_at_start(startup.then_some(&*exe))?;
    }
    link(&exe, &shortcut(NAME)?)?;
    let k = reg_key(NAME);
    let (icon, unq) = (exe.display().to_string(), format!("\"{}\" --uninstall", un.display()));
    for (n, v) in [
        ("DisplayName", NAME), ("DisplayVersion", env!("CARGO_PKG_VERSION")), ("Publisher", "OneDesk"),
        ("DisplayIcon", &icon), ("UninstallString", &unq), ("InstallLocation", &d.display().to_string()),
    ] {
        ensure!(tool("reg.exe", &["add", &k, "/v", n, "/t", "REG_SZ", "/d", v, "/f"])?, "Can't register the program");
    }
    for n in ["NoModify", "NoRepair"] {
        tool("reg.exe", &["add", &k, "/v", n, "/t", "REG_DWORD", "/d", "1", "/f"])?;
    }
    if let Some(o) = old.filter(|o| o != d) {
        // Moved: the old copy goes, and its folder if nothing else is in it.
        let _ = std::fs::remove_file(o.join(EXE));
        let _ = std::fs::remove_file(o.join("uninstall.exe"));
        let _ = std::fs::remove_dir(o);
    }
    if let Some(o) = renamed {
        forget_old(&o)?;
    }
    if !quiet {
        let t = if CLIENT { "Installed. Open it now to pair with your PC?" } else { "Installed. Open OneDesk now?" };
        if ask(t, MB_YESNO | MB_ICONINFORMATION) == IDYES {
            Command::new(&exe).spawn()?;
        }
    }
    Ok(())
}

/// Removes the program under its old name. The hub itself takes over its data when it starts.
fn forget_old(d: &Path) -> Result<()> {
    if CLIENT {
        delete_service(OLD_SERVICE)?;
        firewall(OLD_NAME, None)?;
        let data = env("ProgramData")?.join("ControlHub");
        let _ = std::fs::remove_file(data.join("client.json"));
        let _ = std::fs::remove_dir(data);
    } else {
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(OLD_NAME.replace(' ', ""))) };
    }
    let _ = std::fs::remove_file(shortcut(OLD_NAME)?);
    let _ = std::fs::remove_file(d.join(OLD_EXE));
    let _ = std::fs::remove_file(d.join("uninstall.exe"));
    let _ = std::fs::remove_dir(d);
    let _ = tool("reg.exe", &["delete", &reg_key(OLD_NAME), "/f"]);
    Ok(())
}

fn delete_service(name: PCWSTR) -> Result<()> {
    unsafe {
        let m = OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?;
        if let Ok(s) = OpenServiceW(m, name, 0x10000 /* DELETE */) {
            let _ = DeleteService(s);
            let _ = CloseServiceHandle(s);
        }
        let _ = CloseServiceHandle(m);
    }
    Ok(())
}

fn uninstall(quiet: bool, args: &[String]) -> Result<()> {
    let first = !args.iter().any(|a| a == "--admin");
    if !quiet && first && ask(&format!("Remove {NAME} and its pairings from this computer?"), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Ok(());
    }
    if !elevated(args, "")? {
        return Ok(());
    }
    let d = installed(NAME).map_or_else(default_dir, Ok)?;
    check(&d)?;
    let exe = d.join(EXE);
    if CLIENT {
        stop_service(SERVICE)?;
        delete_service(SERVICE)?;
        firewall(NAME, None)?;
    } else {
        run_at_start(None)?;
    }
    stop_running(&exe);
    std::thread::sleep(Duration::from_millis(300));
    let data = if CLIENT { env("ProgramData")?.join("OneDesk") } else { env("APPDATA")?.join("OneDesk") };
    let file = data.join(if CLIENT { "client.json" } else { "hub.json" });
    let _ = std::fs::remove_file(file);
    // The hub's last pictures of the laptops.
    for e in std::fs::read_dir(&data).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "picture")) {
        let _ = std::fs::remove_file(e.path());
    }
    for f in ["update.json", "update.tmp", if CLIENT { r"updates\OneDeskClient-Setup.exe" } else { r"updates\OneDesk-Setup.exe" }] {
        let _ = std::fs::remove_file(data.join(f));
    }
    let _ = std::fs::remove_dir(data.join("updates"));
    let _ = std::fs::remove_dir(data);
    let _ = std::fs::remove_file(shortcut(NAME)?);
    let _ = std::fs::remove_file(&exe);
    let _ = tool("reg.exe", &["delete", &reg_key(NAME), "/f"]);
    if !quiet {
        ask("Removed.", MB_ICONINFORMATION);
    }
    // This program can't delete itself while running. Only our own file, then the empty folder.
    let cmd = env("SystemRoot")?.join(r"System32\cmd.exe");
    let _ = Command::new(cmd)
        .raw_arg(format!("/c \"ping -n 3 127.0.0.1 >nul & del \"{0}\\uninstall.exe\" & rmdir \"{0}\"\"", d.display()))
        .current_dir(env("SystemRoot")?)
        .creation_flags(NO_WINDOW)
        .spawn();
    Ok(())
}

fn link(exe: &Path, lnk: &Path) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(exe.as_os_str()))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk.as_os_str()), true)?;
    }
    Ok(())
}

/// Only SYSTEM and administrators may change what is in there.
fn protect(d: &Path, readable: bool) -> Result<()> {
    let p = d.display().to_string();
    ensure!(tool("icacls.exe", &[&p, "/setowner", "*S-1-5-32-544", "/T", "/Q"])?, "Can't protect {p}. The drive must use NTFS.");
    // Rights given by name before would survive a mere grant.
    ensure!(tool("icacls.exe", &[&p, "/reset", "/Q"])?, "Can't protect {p}");
    let mut a = vec![p.as_str(), "/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-544:(OI)(CI)F"];
    if readable {
        a.push("*S-1-5-32-545:(OI)(CI)RX");
    }
    a.push("/Q");
    ensure!(tool("icacls.exe", &a)?, "Can't protect {p}");
    Ok(())
}

/// Same value as the hub's own setting.
fn run_at_start(exe: Option<&Path>) -> Result<()> {
    unsafe {
        match exe {
            Some(e) => {
                let v = HSTRING::from(format!("\"{}\" --background", e.display()));
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(NAME.replace(' ', "")), REG_SZ.0, Some(v.as_ptr() as _), (v.len() as u32 + 1) * 2).ok()?;
            }
            None => drop(RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(NAME.replace(' ', "")))),
        }
    }
    Ok(())
}

/// Keys and pairings are readable by SYSTEM and administrators only.
fn protect_data(fresh: bool, inherit: bool) -> Result<()> {
    let d = env("ProgramData")?.join("OneDesk");
    std::fs::create_dir_all(&d)?;
    protect(&d, false)?;
    if fresh {
        // Anything here before the first install did not come from us.
        let _ = std::fs::remove_file(d.join("client.json"));
        // The old name's folder was protected the same way by its own installer.
        let old = env("ProgramData")?.join("ControlHub").join("client.json");
        if inherit && old.is_file() {
            std::fs::copy(old, d.join("client.json")).context("Can't take over the pairings")?;
        }
    }
    Ok(())
}

fn firewall(name: &str, exe: Option<&Path>) -> Result<()> {
    let rule = format!("name={name}");
    tool("netsh.exe", &["advfirewall", "firewall", "delete", "rule", &rule])?;
    if let Some(e) = exe {
        let prog = format!("program={}", e.display());
        for proto in ["protocol=TCP", "protocol=UDP"] {
            let ok = tool("netsh.exe", &[
                "advfirewall", "firewall", "add", "rule", &rule, "dir=in", "action=allow", &prog, proto,
                "localport=47820", "remoteip=localsubnet", "profile=any",
            ])?;
            ensure!(ok, "Can't add the firewall rule");
        }
    }
    Ok(())
}

/// True when the service existed.
fn stop_service(name: PCWSTR) -> Result<bool> {
    unsafe {
        let m = OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?;
        let Ok(s) = OpenServiceW(m, name, SERVICE_STOP | SERVICE_QUERY_STATUS) else {
            let _ = CloseServiceHandle(m);
            return Ok(false);
        };
        let mut st = SERVICE_STATUS::default();
        let _ = ControlService(s, SERVICE_CONTROL_STOP, &mut st);
        for _ in 0..40 {
            if QueryServiceStatus(s, &mut st).is_err() || st.dwCurrentState == SERVICE_STOPPED {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = CloseServiceHandle(s);
        let _ = CloseServiceHandle(m);
        Ok(true)
    }
}

fn create_service(exe: &Path, startup: bool) -> Result<()> {
    let start = if startup { SERVICE_AUTO_START } else { SERVICE_DEMAND_START };
    let bin = HSTRING::from(format!("\"{}\" service", exe.display()));
    unsafe {
        let m = OpenSCManagerW(None, None, SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
        let s = match CreateServiceW(
            m, SERVICE, w!("OneDesk Client"), SERVICE_ALL_ACCESS, SERVICE_WIN32_OWN_PROCESS, start,
            SERVICE_ERROR_NORMAL, &bin, None, None, None, None, None,
        ) {
            Ok(s) => s,
            Err(e) if e.code() == ERROR_SERVICE_EXISTS.to_hresult() => {
                let s = OpenServiceW(m, SERVICE, SERVICE_ALL_ACCESS)?;
                ChangeServiceConfigW(s, SERVICE_WIN32_OWN_PROCESS, start, SERVICE_ERROR_NORMAL, &bin, None, None, None, None, None, None).context("Can't change the service")?;
                s
            }
            Err(e) => bail!("Can't create the service: {e}"),
        };
        // Restart after a crash.
        let mut act = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 3000 }; 3];
        let f = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: 3600, cActions: 3, lpsaActions: act.as_mut_ptr(), ..Default::default() };
        let _ = ChangeServiceConfig2W(s, SERVICE_CONFIG_FAILURE_ACTIONS, Some(&f as *const _ as _));
        let r = StartServiceW(s, None);
        let _ = CloseServiceHandle(s);
        let _ = CloseServiceHandle(m);
        r.context("The service did not start")?;
    }
    Ok(())
}
