import org.apkforge.mobile.*;
import org.json.*;
import java.io.*;
import java.nio.file.*;
public final class ProjectChecksTest{
 public static void main(String[] args)throws Exception{
  File dir=Files.createTempDirectory("apkforge-tests").toFile();
  AgentWorkspace workspace=new AgentWorkspace(dir);
  JSONObject missing=ProjectChecks.check(workspace);
  if(missing.getBoolean("ok")||!missing.getBoolean("nativeSources")==false)
   throw new Exception("Missing index.html should fail");
  workspace.write("index.html","<!doctype html><html><body><script src='app.js'></script></body></html>");
  JSONObject before=ProjectChecks.check(workspace);
  if(before.getBoolean("ok")||!before.toString().contains("app.js"))
   throw new Exception("Must detect missing script");
  workspace.write("app.js","console.log('hello')");
  JSONObject after=ProjectChecks.check(workspace);
  if(!after.getBoolean("ok"))throw new Exception("Web page should pass static checks: "+after);
  workspace.write("rust-android/Cargo.toml","[package]\nname='x'");
  JSONObject nativeMode=ProjectChecks.check(workspace);
  if(!nativeMode.getBoolean("nativeSources")||!nativeMode.toString().contains("НЕ компилирует"))
   throw new Exception("Native limitations must be explicit");
  System.out.println("PROJECT_CHECKS_PASS missing index, missing asset, present asset, native warning");
 }
}
