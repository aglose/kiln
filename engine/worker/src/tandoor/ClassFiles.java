package tandoor;

import java.io.*;
import java.nio.file.*;
import java.nio.file.attribute.BasicFileAttributes;
import java.time.LocalDateTime;
import java.util.*;
import java.util.stream.*;
import java.util.zip.*;

/** The classes in folders, jars and Android library files (their classes.jar and libs/*.jar), one after another, and writing them again. */
final class ClassFiles implements Iterable<ClassFiles.One>, Closeable {
    /** A class by its path, a/b/C.class. Its bytes are read when asked for, so that threads can share that work. */
    record One(String path, Bytes bytes) { }
    interface Bytes { byte[] get() throws IOException; }

    private final List<Path> in;
    private final List<Closeable> open = new ArrayList<>();
    ClassFiles(List<Path> in) { this.in = in; }
    @Override public void close() throws IOException { for (var c : open) c.close(); }

    /** The files D8 would take: no module descriptions, no classes for other Java versions, no resources. */
    static boolean isClass(String path) { return path.endsWith(".class") && !path.endsWith("module-info.class") && !path.regionMatches(true, 0, "META-INF/", 0, 9); }

    @Override public Iterator<One> iterator() { return in.stream().flatMap(p -> { try { return of(p); } catch (IOException e) { throw new UncheckedIOException("cannot read " + p, e); } }).iterator(); }

    private Stream<One> of(Path p) throws IOException {
        if (Files.isDirectory(p)) return list(p).stream().map(n -> new One(n, () -> Files.readAllBytes(p.resolve(n))));
        if (!Files.isRegularFile(p)) throw new NoSuchFileException(p.toString(), null, "no such jar or folder");
        var zip = new ZipFile(p.toFile()); open.add(zip);
        if (!p.toString().endsWith(".aar")) return zip.stream().filter(e -> isClass(e.getName())).map(e -> new One(e.getName(), () -> { try (var s = zip.getInputStream(e)) { return s.readAllBytes(); } }));
        return zip.stream().filter(e -> e.getName().equals("classes.jar") || e.getName().startsWith("libs/") && e.getName().endsWith(".jar")).flatMap(e -> {
            try {
                var z = new ZipInputStream(new BufferedInputStream(zip.getInputStream(e), 1 << 16));
                return Stream.generate(() -> next(z)).takeWhile(Objects::nonNull);
            } catch (IOException x) { throw new UncheckedIOException("cannot read " + p, x); }
        });
    }
    private static One next(ZipInputStream z) {
        try { for (ZipEntry e; (e = z.getNextEntry()) != null; ) if (isClass(e.getName())) { var b = z.readAllBytes(); return new One(e.getName(), () -> b); } return null; }
        catch (IOException e) { throw new UncheckedIOException(e); }
    }

    /** Paths of the classes under a folder, with '/' and in a fixed order. */
    static List<String> list(Path dir) throws IOException {
        var r = new ArrayList<String>(); int cut = dir.toString().length() + 1;
        Files.walkFileTree(dir, new SimpleFileVisitor<>() {
            @Override public FileVisitResult visitFile(Path f, BasicFileAttributes a) { var p = f.toString().substring(cut).replace(File.separatorChar, '/'); if (isClass(p)) r.add(p); return FileVisitResult.CONTINUE; }
        });
        Collections.sort(r); return r;
    }

    /** Writes a jar, without compression because it is only read again. It appears under its name when it is complete. */
    static final class Jar implements Closeable {
        private final Path at, part; private final ZipOutputStream z; private final CRC32 crc = new CRC32(); private boolean done;
        Jar(Path at) throws IOException {
            this.at = at; if (at.getParent() != null) Files.createDirectories(at.getParent());
            part = at.resolveSibling(at.getFileName() + ".part"); z = new ZipOutputStream(new BufferedOutputStream(Files.newOutputStream(part), 1 << 16));
        }
        void put(String path, byte[] b) throws IOException {
            var e = new ZipEntry(path); crc.reset(); crc.update(b);
            e.setMethod(ZipEntry.STORED); e.setSize(b.length); e.setCrc(crc.getValue()); e.setTimeLocal(LocalDateTime.of(1980, 1, 1, 0, 0));
            try { z.putNextEntry(e); } catch (ZipException x) { throw new Tools.No("the class " + path + " is there twice"); }
            z.write(b); z.closeEntry();
        }
        void done() throws IOException { z.close(); Files.move(part, at, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE); done = true; }
        @Override public void close() throws IOException { if (!done) { z.close(); Files.deleteIfExists(part); } }
    }
    /** Writes a file, but leaves one alone whose content stays the same, so that later steps see no change. */
    static boolean write(Path f, byte[] b) throws IOException {
        if (Files.isRegularFile(f) && Files.size(f) == b.length && Arrays.equals(Files.readAllBytes(f), b)) return false;
        Files.createDirectories(f.getParent()); Files.write(f, b); return true;
    }
}
