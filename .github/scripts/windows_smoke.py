"""Opens the built Windows app on a throwaway profile with one made-up note and takes a picture of the screen."""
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


def run_app(profile, log, picture=None):
    """Runs the app for half a minute. It must still be running then."""
    with open(OUT / log, "wb") as out:
        app = subprocess.Popen([APP, "--profile", profile], stdout=out, stderr=out)
        try:
            time.sleep(30)
            if app.poll() is not None:
                sys.exit(f"The app exited with code {app.returncode}:\n{(OUT / log).read_text(errors='replace')}")
            if picture:
                script = profile / "shot.ps1"
                script.write_text(SHOT)
                subprocess.run(["powershell", "-ExecutionPolicy", "Bypass", "-File", script, OUT / picture], check=True)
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
run_app(profile, "with-note.log", "with-note.png")
