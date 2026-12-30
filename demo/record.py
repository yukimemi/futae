"""Drives futae in a real window with real key presses and records it as a GIF.

futae draws its own window, so a terminal recorder like VHS can't be used.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

WIDTH, HEIGHT, CAPTION = 1100, 640, 44
FPS = 12
# The panes show where the files are, so not a random name.
WORK = Path("/tmp/futae-demo")
MODIFIED = 1767603600  # 2026-01-05 09:00 UTC
CONFIG = """
auto_update = false
font_family = "Noto Sans CJK JP"
preview_font_family = "Noto Sans Mono CJK JP"
font_size = 16
"""
OPENBOX = """<?xml version="1.0"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <applications>
    <application class="*"><decor>no</decor><focus>yes</focus><maximized>yes</maximized></application>
  </applications>
</openbox_config>
"""
FILES = {
    "atlas/docs/guide.md": "# Guide\n",
    "atlas/src/main.rs": "fn main() {}\n",
    "atlas/CHANGELOG.md": "# Changelog\n\n- First release\n",
    "atlas/README.md": "# Atlas\n\nA small example project.\n\n- Two lists, nothing else\n- vim keys\n- Undo\n",
    "atlas/議事録-2025.md": "# 議事録 2025\n\n- 公開の準備\n- 次回の日程\n",
    "atlas/議事録-2026.md": "# 議事録 2026\n\n- デモの録画\n- 次のリリース\n",
    "backup/2025/notes.md": "# Notes\n",
    "backup/todo.txt": "Back up the meeting notes\n",
}
IMAGES = {
    "atlas/photo-dawn.png": ("0x1e1e2e", "0xfab387"),
    "atlas/photo-dusk.png": ("0x89b4fa", "0xcba6f7"),
}


def wait_until(what, condition, timeout=20):
    deadline = time.monotonic() + timeout
    while not condition():
        if time.monotonic() > deadline:
            raise TimeoutError(what)
        time.sleep(0.05)


class Recorder:
    def __init__(self, work, app):
        self.work = work
        self.app = app
        self.captions = []
        self.video = work / "demo.mkv"
        self.ffmpeg = subprocess.Popen([
            "ffmpeg", "-v", "error", "-progress", "pipe:1", "-stats_period", "0.1",
            "-f", "x11grab", "-draw_mouse", "0", "-framerate", str(FPS),
            "-video_size", f"{WIDTH}x{HEIGHT}", "-i", os.environ["DISPLAY"],
            "-c:v", "libx264rgb", "-preset", "ultrafast", "-tune", "zerolatency", "-qp", "0",
            str(self.video),
        ], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        for line in self.ffmpeg.stdout:
            key, _, value = line.strip().partition("=")
            if key == "out_time_us" and value.isdigit() and int(value) > 0:
                self.start = time.monotonic() - int(value) / 1e6
                break
        else:
            raise RuntimeError("ffmpeg recorded nothing")

    def caption(self, text):
        self.captions.append((time.monotonic() - self.start, text))

    def keys(self, *keys, pause=0.35):
        for key in keys:
            assert self.app.poll() is None, "futae has exited"
            subprocess.run(["xdotool", "key", "--clearmodifiers", key], check=True)
            time.sleep(pause)

    def stop(self):
        self.end = time.monotonic() - self.start
        self.ffmpeg.communicate("q", timeout=30)
        assert self.ffmpeg.returncode == 0

    def write(self, output):
        filters = [f"pad=iw:ih+{CAPTION}:0:0:color=0x11111b"]
        ends = [start for start, _ in self.captions[1:]] + [self.end + 1]
        for ix, ((start, text), end) in enumerate(zip(self.captions, ends)):
            # A file needs no escaping.
            file = self.work / f"caption-{ix}.txt"
            file.write_text(text, encoding="utf-8")
            filters.append(
                f"drawtext=font='Noto Sans CJK JP':textfile={file}:expansion=none:fontsize=20"
                f":fontcolor=0xcdd6f4:x=(w-tw)/2:y={HEIGHT}+({CAPTION}-lh)/2"
                f":enable='gte(t,{start:.2f})*lt(t,{end:.2f})'"
            )
        filters.append(
            "split[a][b];[a]palettegen=stats_mode=full[p];"
            "[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
        )
        subprocess.run([
            "ffmpeg", "-v", "error", "-y", "-i", str(self.video), "-vf", ",".join(filters),
            "-loop", "0", str(output),
        ], check=True)


def play(recorder, home):
    atlas, backup, keys, caption = home / "atlas", home / "backup", recorder.keys, recorder.caption

    caption("Two panes, vim keys")
    time.sleep(1.2)
    keys("j", "j", "j")
    time.sleep(0.6)

    caption("w   preview")
    keys("w")
    time.sleep(1)
    caption("/dawn   search")
    keys("slash", *"dawn", pause=0.15)
    keys("Return")
    time.sleep(1.3)
    keys("j")
    time.sleep(1.3)

    caption("/giji   search Japanese names in romaji")
    keys("slash", *"giji", pause=0.15)
    keys("Return")
    time.sleep(1.8)
    keys("w")
    time.sleep(0.6)

    notes = [backup / "議事録-2025.md", backup / "議事録-2026.md"]
    caption("Space   mark")
    keys("space", "space", pause=0.6)
    caption("gc   copy to the other pane")
    keys("g", "c", pause=0.2)
    wait_until("the copies", lambda: all(note.is_file() for note in notes))
    time.sleep(2)

    readme = atlas / "README.md"
    caption("D   move to the trash")
    keys("slash", *"readme", pause=0.12)
    keys("Return", "D")
    time.sleep(1.2)
    keys("y")
    wait_until("the trashing", lambda: not readme.exists())
    time.sleep(1.5)
    caption("u   undo")
    keys("u")
    wait_until("the undo", readme.is_file)
    time.sleep(1.5)
    caption("u   undo the copy too")
    keys("u")
    wait_until("the second undo", lambda: not any(note.exists() for note in notes))
    time.sleep(2.5)


def verify(path):
    metadata = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0",
        "-show_entries", "stream=codec_name,width,height:format=duration,size", "-of", "json", str(path),
    ]))
    stream, = metadata["streams"]
    assert stream["codec_name"] == "gif", stream
    assert (stream["width"], stream["height"]) == (WIDTH, HEIGHT + CAPTION), stream
    assert 10 <= float(metadata["format"]["duration"]) <= 60, metadata
    assert int(metadata["format"]["size"]) <= 5_000_000, metadata
    # Without the captions, which change even if futae draws nothing.
    hashes = subprocess.check_output([
        "ffmpeg", "-v", "error", "-i", str(path), "-vf", f"crop={WIDTH}:{HEIGHT}:0:0",
        "-f", "framemd5", "-",
    ], text=True)
    distinct = {line.rsplit(",", 1)[-1] for line in hashes.splitlines() if not line.startswith("#")}
    assert len(distinct) > 20, f"only {len(distinct)} distinct frames"
    print(json.dumps(metadata), f"{len(distinct)} distinct frames")


def main():
    binary, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    # Replaces the output only once verified, so a failed run keeps the last good GIF.
    recording = output.with_name(f"{output.stem}.recording{output.suffix}")
    work, home = WORK, WORK / "home"
    # Left behind by a run that was killed.
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir()
    try:
        for name, text in FILES.items():
            file = home / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text, encoding="utf-8")
        for name, (top, bottom) in IMAGES.items():
            subprocess.run([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i",
                f"gradients=s=960x640:c0={top}:c1={bottom}:x0=0:y0=0:x1=0:y1=640:nb_colors=2",
                "-frames:v", "1", str(home / name),
            ], check=True)
        for path in home.rglob("*"):
            os.utime(path, (MODIFIED, MODIFIED))
        config, openbox = work / "config.toml", work / "openbox.xml"
        config.write_text(CONFIG, encoding="utf-8")
        openbox.write_text(OPENBOX, encoding="utf-8")

        env = {key: value for key, value in os.environ.items()
               if not key.startswith("XDG_") and key != "WAYLAND_DISPLAY"}
        env |= {"HOME": str(home), "LC_ALL": "C.UTF-8", "TZ": "UTC"}
        manager = subprocess.Popen(["openbox", "--config-file", str(openbox)], env=env)
        app = subprocess.Popen(
            [str(binary), "--config", str(config), str(home / "atlas"), str(home / "backup")], env=env)
        try:
            subprocess.run(
                ["xdotool", "search", "--sync", "--onlyvisible", "--name", "^futae$", "windowactivate", "--sync"],
                check=True, timeout=30)
            # The first frames, and the dictionary for romaji.
            time.sleep(4)
            recorder = Recorder(work, app)
            try:
                play(recorder, home)
            finally:
                recorder.stop()
                # Also after a failure, to show what went wrong.
                output.parent.mkdir(parents=True, exist_ok=True)
                recorder.write(recording)
        finally:
            for process in (app, manager):
                process.terminate()
                process.wait(timeout=10)
    finally:
        shutil.rmtree(work)
    verify(recording)
    os.replace(recording, output)


if __name__ == "__main__":
    main()
