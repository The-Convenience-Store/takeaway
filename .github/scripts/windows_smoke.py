"""Opens the built Windows app on a throwaway profile with one made-up note and takes a picture of the screen."""
import ctypes
import pathlib
import sqlite3
import subprocess
import sys
import tempfile
import time

APP = pathlib.Path("apps/desktop-gpui/target/x86_64-pc-windows-msvc/debug/desktop-gpui.exe").resolve()
OUT = pathlib.Path("windows-smoke").resolve()
SHOT = """
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
$area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$image = New-Object System.Drawing.Bitmap $area.Width, $area.Height
[System.Drawing.Graphics]::FromImage($image).CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
$image.Save($args[0])
"""


def take(profile, picture):
    script = profile / "shot.ps1"
    script.write_text(SHOT)
    subprocess.run(["powershell", "-ExecutionPolicy", "Bypass", "-File", script, OUT / picture], check=True)


def click(x, y):
    """Clicks a point of the runner's 1024 by 768 screen."""
    ctypes.windll.user32.SetCursorPos(x, y)
    ctypes.windll.user32.mouse_event(2, 0, 0, 0, 0)
    ctypes.windll.user32.mouse_event(4, 0, 0, 0, 0)


def run_app(profile, log, pictures=()):
    """Runs the app for half a minute. It must still be running then.

    Each of `pictures` is a name and where to click first, if anywhere."""
    with open(OUT / log, "wb") as out:
        app = subprocess.Popen([APP, "--profile", profile], stdout=out, stderr=out)
        try:
            time.sleep(30)
            if app.poll() is not None:
                sys.exit(f"The app exited with code {app.returncode}:\n{(OUT / log).read_text(errors='replace')}")
            for picture, point in pictures:
                if point:
                    click(*point)
                    time.sleep(5)
                take(profile, picture)
        finally:
            app.kill()
            app.wait()
    print((OUT / log).read_text(errors="replace"))


OUT.mkdir(exist_ok=True)
profile = pathlib.Path(tempfile.mkdtemp())
run_app(profile, "first-run.log")
with sqlite3.connect(profile / "library.sqlite") as db:
    db.execute("INSERT OR REPLACE INTO app_settings (id, value_json) VALUES ('onboarding_needed', 'false')")
    db.execute("INSERT INTO sessions (id, title) VALUES ('smoke-note', 'Made-up note: planting the herb bed')")
db.close()
NOTE, SETTINGS = (482, 170), (64, 697)
PICTURES = [("with-note.png", None), ("note.png", NOTE), ("settings.png", SETTINGS)]
run_app(profile, "light.log", PICTURES)
with sqlite3.connect(profile / "library.sqlite") as db:
    db.execute("INSERT OR REPLACE INTO app_settings (id, value_json) VALUES ('theme', '\"dark\"')")
db.close()
run_app(profile, "dark.log", [("dark-" + name, point) for name, point in PICTURES])
