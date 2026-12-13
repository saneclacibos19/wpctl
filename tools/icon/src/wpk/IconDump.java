package wpk;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.res.AssetManager;
import android.content.res.Resources;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.PrintWriter;
import java.lang.reflect.Method;

/** Writes label + 192px PNG icon for each "package<TAB>apk" line read from args[0]. */
public final class IconDump {
    public static void main(String[] args) throws Exception {
        android.os.Looper.prepareMainLooper();
        Object thread = Class.forName("android.app.ActivityThread").getMethod("systemMain").invoke(null);
        Context ctx = (Context) thread.getClass().getMethod("getSystemContext").invoke(thread);
        PackageManager pm = ctx.getPackageManager();
        File out = new File(args[1]);
        out.mkdirs();
        PrintWriter meta = new PrintWriter(new File(out, "labels.tsv"), "UTF-8");
        BufferedReader in = new BufferedReader(new FileReader(args[0]));
        int density = ctx.getResources().getDisplayMetrics().densityDpi;
        String line;
        while ((line = in.readLine()) != null) {
            int t = line.indexOf('\t');
            if (t < 0) continue;
            String pkg = line.substring(0, t);
            String apk = line.substring(t + 1);
            AssetManager am = null;
            try {
                PackageInfo pi = pm.getPackageArchiveInfo(apk, 0);
                if (pi == null || pi.applicationInfo == null) continue;
                ApplicationInfo ai = pi.applicationInfo;
                ai.sourceDir = apk;
                ai.publicSourceDir = apk;
                am = AssetManager.class.getDeclaredConstructor().newInstance();
                am.getClass().getMethod("addAssetPath", String.class).invoke(am, apk);
                Resources res = new Resources(am, ctx.getResources().getDisplayMetrics(),
                        ctx.getResources().getConfiguration());
                CharSequence label = ai.labelRes != 0 ? res.getText(ai.labelRes)
                        : (ai.nonLocalizedLabel != null ? ai.nonLocalizedLabel : pkg);
                Drawable d = ai.icon != 0 ? res.getDrawableForDensity(ai.icon, density, null)
                        : pm.getDefaultActivityIcon();
                int size = 192;
                Bitmap bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888);
                Canvas c = new Canvas(bmp);
                d.setBounds(0, 0, size, size);
                d.draw(c);
                try (FileOutputStream fos = new FileOutputStream(new File(out, pkg + ".png"))) {
                    bmp.compress(Bitmap.CompressFormat.PNG, 100, fos);
                }
                bmp.recycle();
                meta.println(pkg + "\t" + label.toString().replace('\t', ' ').replace('\n', ' '));
                meta.flush();
            } catch (Throwable e) {
                System.err.println(pkg + ": " + e);
            } finally {
                if (am != null) {
                    try { am.close(); } catch (Throwable ignored) {}
                }
            }
        }
        in.close();
        meta.close();
    }
}
