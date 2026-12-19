package org.apkforge.webapp;
import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;
import android.view.Gravity;
public class NativeHost extends Activity{
  private native int number();
  static{ System.loadLibrary("apkforge"); }
  @Override public void onCreate(Bundle b){
    super.onCreate(b);
    TextView v=new TextView(this);v.setGravity(Gravity.CENTER);v.setTextSize(22);
    v.setText("APKForge JNI: "+number());
    setContentView(v);
  }
}
