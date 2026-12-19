package org.apkforge.mobile;

import org.json.*;
import java.io.*;
import java.util.*;
import java.util.regex.*;

/**
 * Deterministic file/reference checks. Never reports native compilation success.
 * Not a substitute for full device/UI/integration testing.
 */
public final class ProjectChecks {
    private static final Pattern REF=Pattern.compile(
        "(?is)<(?:script|link|img|source|audio|video|iframe)\\b[^>]*?\\b(?:src|href|poster)\\s*=\\s*['\\\"]([^'\\\"]+)['\\\"]");
    private ProjectChecks(){}
    public static JSONObject check(AgentWorkspace ws)throws Exception{
        JSONArray errors=new JSONArray(),warnings=new JSONArray(),checks=new JSONArray();
        List<AgentWorkspace.FileRecord> files=ws.listRecords();
        Set<String> paths=new HashSet<>();
        boolean nativeFiles=false;
        for(AgentWorkspace.FileRecord f:files){
            paths.add(f.path);
            String p=f.path.toLowerCase(Locale.ROOT);
            if(p.endsWith(".rs")||p.endsWith(".kt")||p.endsWith(".java")
               ||p.endsWith(".gradle")||p.equals("cargo.toml")||p.endsWith("/cargo.toml"))
                nativeFiles=true;
        }
        boolean hasIndex=ws.exists("index.html");
        checks.put("Проверка входного файла index.html");
        if(!hasIndex){
            errors.put("Нет index.html. APKForge может собирать WebView-приложения, но не Rust/Kotlin/Gradle.");
        }else{
            String html=ws.read("index.html");
            if(html.trim().length()<20)warnings.put("index.html почти пуст");
            if(!html.toLowerCase(Locale.ROOT).contains("<html")||
                !html.toLowerCase(Locale.ROOT).contains("<body"))
                warnings.put("Нет явных тегов html/body — браузер может восстановить их автоматически");
            Matcher match=REF.matcher(html);
            while(match.find()){
                String ref=match.group(1).trim();
                if(ref.isEmpty()||ref.startsWith("#")||ref.startsWith("data:")
                   ||ref.startsWith("javascript:")||ref.startsWith("mailto:"))continue;
                if(ref.startsWith("http://")||ref.startsWith("https://")
                    ||ref.startsWith("//")){
                    warnings.put("Внешний ресурс "+ref.substring(0,Math.min(ref.length(),160))+
                        " не будет загружен офлайн при автоматической проверке");
                    continue;
                }
                String relative=ref.split("[?#]",2)[0];
                while(relative.startsWith("./"))relative=relative.substring(2);
                if(relative.startsWith("/"))relative=relative.substring(1);
                if(relative.isEmpty())continue;
                try{
                    AgentWorkspace.validatePath(relative);
                    if(!paths.contains(relative))
                        errors.put("Отсутствует локальный ресурс: "+relative);
                }catch(IOException e){
                    warnings.put("Не удалось проверить ссылку: "+relative.substring(0,Math.min(90,relative.length())));
                }
            }
            checks.put("Проверка локальных ссылок в index.html");
        }
        if(nativeFiles)warnings.put(
            "Найдены исходники Rust/Kotlin/Java/Gradle. Локальная веб-проверка НЕ компилирует и НЕ тестирует нативное Android-приложение.");
        return new JSONObject().put("ok",errors.length()==0)
            .put("entry",hasIndex).put("fileCount",files.size())
            .put("errors",errors).put("warnings",warnings).put("checks",checks)
            .put("nativeSources",nativeFiles)
            .put("scope","Статические проверки ссылок и веб-ресурсов");
    }
}
