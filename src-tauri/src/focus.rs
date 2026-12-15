//! Keeps keyboard focus with whatever the user was looking at when the overlay re-appears after a
//! capture, so a screenshot never activates the overlay, steals focus from the page being read, or
//! makes the desktop raise an attention notification ("ScreenSolver is ready", taskbar flash).

/// Remembers the foreground window before a capture and gives focus back to it afterwards.
///
/// Windows: the process that receives a global hotkey is allowed to take the foreground, so
/// re-showing the overlay would activate it. Restoring the previous foreground window undoes that.
/// Other platforms rely on the overlay being made non-focusable while it is shown (see
/// `show_overlay`), so this is a no-op there.
pub struct ForegroundGuard {
    /// Stored as an integer so the guard stays `Send` across the awaits of the capture task.
    #[cfg(target_os = "windows")]
    previous: isize,
}

impl ForegroundGuard {
    pub fn capture() -> Self {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
            Self {
                previous: unsafe { GetForegroundWindow() } as isize,
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }

    /// Gives focus back only when the overlay (`overlay_hwnd`, 0 on other platforms) took it. If
    /// the user switched to some other window during the capture, that choice is left alone.
    pub fn restore(&self, overlay_hwnd: isize) {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::Foundation::HWND;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, SetForegroundWindow,
            };
            let previous = self.previous as HWND;
            if previous.is_null() || overlay_hwnd == 0 || self.previous == overlay_hwnd {
                return;
            }
            unsafe {
                if GetForegroundWindow() as isize == overlay_hwnd {
                    SetForegroundWindow(previous);
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = overlay_hwnd;
    }
}
