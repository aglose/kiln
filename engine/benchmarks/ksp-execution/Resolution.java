import java.io.*;
import java.nio.file.*;
import java.util.*;
import com.google.devtools.ksp.impl.KotlinSymbolProcessing;
import com.google.devtools.ksp.processing.*;
import com.google.devtools.ksp.symbol.*;

public final class Resolution {
  static class Test implements SymbolProcessor {
    CodeGenerator output;
    boolean written;
    public List<KSAnnotated> process(Resolver r){
      if (written) return List.of();
      written = true;
      var data = new ArrayList<String>();
      var it = r.getSymbolsWithAnnotation("api.Other", false).iterator();
      while (it.hasNext()) {
        var symbol = it.next();
        var name = symbol instanceof KSDeclaration d ? d.getSimpleName() : ((KSValueParameter) symbol).getName();
        data.add(name.asString());
      }
      try (var file = output.createNewFile(new Dependencies(true), "", "symbols", "txt")) {
        file.write(String.join(",", data).getBytes(java.nio.charset.StandardCharsets.UTF_8));
      } catch (IOException ex) {
        throw new UncheckedIOException(ex);
      }
      return List.of();
    }
  }

  static String run(File home, File std, boolean psi) throws IOException {
    var out = new File(home,"out-"+psi);
    var b=new KSPJvmConfig.Builder();
    b.moduleName = "fixture";
    b.setSourceRoots(List.of(new File(home,"Api.kt"),new File(home,"Use.kt")));
    b.setJavaSourceRoots(List.of(new File(home,"java")));
    b.setCommonSourceRoots(List.of());
    b.setLibraries(List.of(std)); b.setFriends(List.of());
    b.setJdkHome(new File(System.getProperty("java.home")));
    b.projectBaseDir=home;
    b.outputBaseDir=out;
    b.cachesDir=new File(out,"cache");
    b.classOutputDir=new File(out,"classes");
    b.kotlinOutputDir=new File(out,"kotlin"); b.javaOutputDir=new File(out,"java");b.resourceOutputDir=new File(out,"resources");
    b.languageVersion="2.3"; b.apiVersion="2.3"; b.jvmTarget="17";
    b.setProcessorOptions(Map.of()); b.setIncremental(false);
    b.setExperimentalPsiResolution(psi);
    var test=new Test();
    var code = new KotlinSymbolProcessing(b.build(), List.of((SymbolProcessorProvider)env->{test.output=env.getCodeGenerator(); return test;}),new KSPLogger() {
      public void logging(String m,KSNode n){} public void info(String m,KSNode n){}
      public void warn(String m,KSNode n){System.out.println(m);}
      public void error(String m,KSNode n){throw new AssertionError(m);}
      public void exception(Throwable t){throw new AssertionError(t);}
    }).execute();
    if(code!=KotlinSymbolProcessing.ExitCode.OK) throw new AssertionError(code);
    return Files.readString(out.toPath().resolve("resources/symbols.txt"));
  }
  static void check(String[] args) throws IOException {
    var home=new File(args[0]); var std=new File(args[1]);
    var ref=run(home,std,false);
    var alt=run(home,std,true);
    System.out.println("Default " + ref + ", experimental PSI " + alt);
    if (!ref.equals("x,second,x") || !alt.equals("x,x,second")) {
      throw new AssertionError("Unexpected declaration sequence");
    }
  }

  public static void main(String[] args) {
    // KSP starts background threads that outlive a standalone invocation.
    try {
      check(args);
      System.exit(0);
    } catch (Throwable t) {
      t.printStackTrace();
      System.exit(1);
    }
  }
}
