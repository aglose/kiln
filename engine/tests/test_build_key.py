from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from build_key import asked


class Trace(unittest.TestCase):
    def asked(self, trace):
        with TemporaryDirectory() as folder:
            path = Path(folder) / "trace"
            path.write_text(trace)
            return set(asked(path, "/project"))

    def test_a_process_keeps_the_folder_it_was_started_in(self):
        # The order of CMake and its compiler, whose first call ends after CMake went back.
        self.assertIn("/project/build/Id.cpp", self.asked("""\
10 chdir("/project/build") = 0
10 clone(child_stack=NULL, flags=CLONE_CHILD_CLEARTID|SIGCHLD) = 11
11 execve("/usr/bin/clang", ["clang"], 0x1 /* 9 vars */ <unfinished ...>
10 chdir("/project") = 0
11 <... execve resumed>) = 0
11 openat(AT_FDCWD, "Id.cpp", O_RDONLY) = 3</project/build/Id.cpp>
"""))

    def test_a_process_may_ask_before_its_start_is_reported(self):
        seen = self.asked("""\
10 chdir("/project/build") = 0
10 vfork( <unfinished ...>
11 chdir("inner") = 0
10 <... vfork resumed>) = 11
10 chdir("/project") = 0
11 openat(AT_FDCWD, "Id.cpp", O_RDONLY) = -1 ENOENT (No such file or directory)
""")
        self.assertIn("/project/build/inner/Id.cpp", seen)

    def test_threads_share_a_folder(self):
        self.assertIn("/project/build/Id.cpp", self.asked("""\
10 clone3({flags=CLONE_VM|CLONE_FS|CLONE_THREAD, exit_signal=0}, 88) = 11
10 chdir("/project/build") = 0
11 openat(AT_FDCWD, "Id.cpp", O_RDONLY) = -1 ENOENT (No such file or directory)
"""))


if __name__ == "__main__":
    unittest.main()
