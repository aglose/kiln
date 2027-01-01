package probe;
import java.nio.file.*;
import java.util.*;
import org.jetbrains.kotlin.backend.common.extensions.*;
import org.jetbrains.kotlin.compiler.plugin.CompilerPluginRegistrar;
import org.jetbrains.kotlin.config.CompilerConfiguration;
import org.jetbrains.kotlin.ir.declarations.*;
public class Observer extends CompilerPluginRegistrar implements IrGenerationExtension {
 public String getPluginId(){return "proof.observer";}
 public boolean getSupportsK2(){return true;}
 public void registerExtensions(ExtensionStorage ex, CompilerConfiguration config){ex.registerExtension(IrGenerationExtension.Companion,this);}
 public void generate(IrModuleFragment module,IrPluginContext ctx){
   try {
    var f=ctx.getClass().getDeclaredField("lookupsWithoutSpecificFile");
    if(!f.trySetAccessible()) throw new IllegalStateException("No visibility");
    var reads=new TreeSet<String>();
    for(Object fq:(Set<?>)f.get(ctx)) reads.add(fq.toString());
    var files=module.getFiles().stream().map(m->Path.of(m.getFileEntry().getName()).getFileName().toString()).sorted().toList();
    Files.writeString(Path.of(System.getenv("TANDOOR_KMP_METRO_PROBE"),"events"),String.join(",",files)+"\t"+String.join(" ",reads)+"\n",StandardOpenOption.CREATE,StandardOpenOption.APPEND);
   } catch(Exception e){throw new IllegalStateException(e);}
 }
}
