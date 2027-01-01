"""The JVM of the tests: it ends at once, keeps what shutdown hooks do, and dies with Tandoor. Needs JDK 17 or newer."""
import os
from pathlib import Path
import shutil
import socket
import subprocess
from tempfile import TemporaryDirectory
import time
import unittest

RUNNER = Path(__file__).resolve().parents[1] / "worker/src/tandoor/run/Tests.java"
JAVA = Path(os.environ["JAVA_HOME"]) / "bin" if os.environ.get("JAVA_HOME") else Path(shutil.which("java")).resolve().parent
# How the tests end, in the place of JUnit.
MAIN = """package tandoor.run;
public class Main {
    public static void main(String[] a) {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            try {
                if (a[1].equals("hang")) { System.out.println("hanging"); Thread.sleep(60_000); }
                java.nio.file.Files.writeString(java.nio.file.Path.of("hook.txt"), "ran");
            } catch (Exception e) { throw new RuntimeException(e); }
            System.out.println("hook " + System.currentTimeMillis());
        }));
        Tests.main(new String[] { a[0] }, (classes, only, xml) -> {
            System.out.print("buffered ");
            for (var t : Thread.getAllStackTraces().keySet()) if (t.getName().equals("tandoor")) t.interrupt();
            Thread.sleep(200);
            if (a[1].equals("seven")) System.exit(7);
            if (a[1].equals("broken")) throw new IllegalStateException("broken");
        });
    }
}
"""


class TestExit(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.root = Path(temp.name)
        (cls.root / "Main.java").write_text(MAIN)
        subprocess.run([JAVA / "javac", "--release", "17", "-d", cls.root, RUNNER, cls.root / "Main.java"], check=True)

    def start(self, how, piped_plan=False):
        plan = f"out\t{self.root}/out.txt\nxml\t{self.root}\n".encode()
        (self.root / "ask.txt").write_bytes(plan)
        for name in ("hook.txt", "out.txt"):
            (self.root / name).unlink(missing_ok=True)
        ours, its = socket.socketpair()
        self.addCleanup(ours.close)
        with its:
            process = subprocess.Popen([JAVA / "java", "-cp", self.root, "tandoor.run.Main", "-" if piped_plan else "ask.txt", how],
                                       cwd=self.root, stdin=its, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(process.stderr.close)
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.wait)
        self.addCleanup(process.kill)
        if piped_plan:
            ours.sendall(len(plan).to_bytes(4, "big") + plan)
        return ours, process

    def test_exit_is_immediate_and_complete(self):
        for how, code in (("good", 0), ("seven", 7), ("broken", 1)):
            for piped_plan in (False, True):
                with self.subTest(how=how, piped_plan=piped_plan):
                    delays = []
                    # The best of three: another program may hold up one of them.
                    for _ in range(3):
                        _, process = self.start(how, piped_plan)
                        out = process.stdout.read()
                        self.assertEqual(process.wait(30), code)
                        delays.append(time.time() - int(out.split()[-1]) / 1000)
                        self.assertTrue(out.startswith("buffered hook "), out)
                        self.assertEqual((self.root / "hook.txt").read_text(), "ran")
                    # A thread that is blocked in a read costs at least 0.3 s.
                    self.assertLess(min(delays), 0.25, delays)

    def test_dies_with_tandoor_even_in_a_hook(self):
        ours, process = self.start("hang")
        self.assertIn("hanging", process.stdout.readline())
        time.sleep(0.5)
        self.assertIsNone(process.poll())
        ours.close()
        self.assertEqual(process.wait(10), 3)
        self.assertFalse((self.root / "hook.txt").exists())


if __name__ == "__main__":
    unittest.main()
