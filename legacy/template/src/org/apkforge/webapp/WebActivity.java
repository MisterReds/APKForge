package org.apkforge.webapp;

import android.app.Activity;
import android.os.Bundle;
import android.webkit.*;
import android.net.Uri;
import java.io.*;
import java.util.Locale;

public class WebActivity extends Activity {
    private WebView browser;
    private static final String DOMAIN="appassets.androidplatform.net";

    private static String mime(String name){
        String x=name.toLowerCase(Locale.ROOT);
        if(x.endsWith(".html")||x.endsWith(".htm"))return "text/html";
        if(x.endsWith(".js")||x.endsWith(".mjs"))return "application/javascript";
        if(x.endsWith(".css"))return "text/css";
        if(x.endsWith(".json")||x.endsWith(".map"))return "application/json";
        if(x.endsWith(".svg"))return "image/svg+xml";
        if(x.endsWith(".png"))return "image/png";
        if(x.endsWith(".jpg")||x.endsWith(".jpeg"))return "image/jpeg";
        if(x.endsWith(".webp"))return "image/webp";
        if(x.endsWith(".gif"))return "image/gif";
        if(x.endsWith(".ico"))return "image/x-icon";
        if(x.endsWith(".woff2"))return "font/woff2";
        if(x.endsWith(".woff"))return "font/woff";
        if(x.endsWith(".ttf"))return "font/ttf";
        if(x.endsWith(".wasm"))return "application/wasm";
        if(x.endsWith(".xml"))return "text/xml";
        if(x.endsWith(".txt"))return "text/plain";
        if(x.endsWith(".mp4"))return "video/mp4";
        if(x.endsWith(".webm"))return "video/webm";
        if(x.endsWith(".pdf"))return "application/pdf";
        return "application/octet-stream";
    }
    @Override public void onCreate(Bundle state){
        super.onCreate(state);
        browser=new WebView(this);
        WebSettings s=browser.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setAllowFileAccess(false);
        s.setAllowContentAccess(false);
        s.setAllowFileAccessFromFileURLs(false);
        s.setAllowUniversalAccessFromFileURLs(false);
        browser.setWebChromeClient(new WebChromeClient());
        browser.setWebViewClient(new WebViewClient(){
            @Override public WebResourceResponse shouldInterceptRequest(WebView v,WebResourceRequest request){
                Uri uri=request.getUrl();
                if(!DOMAIN.equalsIgnoreCase(uri.getHost())||!"https".equals(uri.getScheme()))return null;
                String path=uri.getPath();
                if(path==null||path.equals("/"))path="/index.html";
                if(path.startsWith("/"))path=path.substring(1);
                if(path.length()==0||path.contains("..")||path.indexOf('\\')>=0||path.indexOf(':')>=0){
                    return new WebResourceResponse("text/plain","UTF-8",new ByteArrayInputStream(new byte[0]));
                }
                try{return new WebResourceResponse(mime(path),"UTF-8",getAssets().open(path));}
                catch(IOException notFound){
                    // For client-side SPA navigation, return the main HTML when a route has no extension.
                    if(!path.substring(path.lastIndexOf('/')+1).contains(".")){
                        try{return new WebResourceResponse("text/html","UTF-8",getAssets().open("index.html"));}
                        catch(IOException ignored){}
                    }
                    return new WebResourceResponse("text/plain","UTF-8",new ByteArrayInputStream(new byte[0]));
                }
            }
        });
        setContentView(browser);
        browser.loadUrl("https://"+DOMAIN+"/index.html");
    }
    @Override public void onBackPressed(){
        if(browser!=null&&browser.canGoBack())browser.goBack();
        else super.onBackPressed();
    }
    @Override protected void onDestroy(){
        if(browser!=null)browser.destroy();
        super.onDestroy();
    }
}
