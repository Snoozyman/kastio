// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.view.View
import android.widget.RemoteViews
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/**
 * The home-screen widget: the saved device's name, the cast state, and one
 * button that does what the tile does. Redrawn whenever the cast state or the
 * saved device changes ([CastWidget.refresh]).
 */
class CastWidgetProvider : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        CastWidget.refresh(context)
    }
}

object CastWidget {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /** What the button does in each state. */
    enum class Button { CHOOSE, CAST, STOP }

    /** The status line and button for a state; pure, so it can be tested. */
    fun look(state: CastState, hasDevice: Boolean): Pair<Int, Button> = when {
        state == CastState.STREAMING -> R.string.widget_casting to Button.STOP
        state == CastState.WAITING -> R.string.widget_connecting to Button.STOP
        !hasDevice -> R.string.widget_no_device to Button.CHOOSE
        else -> R.string.widget_ready to Button.CAST
    }

    fun refresh(context: Context) {
        val app = context.applicationContext
        scope.launch {
            val manager = AppWidgetManager.getInstance(app)
            val component = ComponentName(app, CastWidgetProvider::class.java)
            if (manager.getAppWidgetIds(component).isEmpty()) return@launch
            manager.updateAppWidget(component, views(app, Devices.load(app)))
        }
    }

    private fun views(context: Context, device: Device?): RemoteViews {
        val (status, button) = look(CastService.state.value, device != null)
        val views = RemoteViews(context.packageName, R.layout.widget_cast)
        views.setTextViewText(R.id.widget_device, device?.name ?: context.getString(R.string.app_name))
        views.setTextViewText(R.id.widget_status, context.getString(status))
        views.setTextViewText(
            R.id.widget_button,
            context.getString(
                when (button) {
                    Button.CHOOSE -> R.string.widget_choose
                    Button.CAST -> R.string.widget_cast
                    Button.STOP -> R.string.widget_stop
                },
            ),
        )
        views.setViewVisibility(R.id.widget_button, View.VISIBLE)
        val pick = PendingIntent.getActivity(
            context,
            REQUEST_PICK,
            Intent(context, SettingsActivity::class.java)
                .putExtra(SettingsActivity.EXTRA_PICK, true)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        views.setOnClickPendingIntent(R.id.widget_info, pick)
        val action = when (button) {
            Button.CHOOSE -> pick
            // The same consent step the tile uses; Android asks for every cast.
            Button.CAST -> PendingIntent.getActivity(
                context,
                REQUEST_CAST,
                Intent(context, CaptureActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_IMMUTABLE,
            )
            Button.STOP -> PendingIntent.getService(
                context,
                REQUEST_STOP,
                Intent(context, CastService::class.java).setAction(CastService.ACTION_STOP),
                PendingIntent.FLAG_IMMUTABLE,
            )
        }
        views.setOnClickPendingIntent(R.id.widget_button, action)
        return views
    }

    private const val REQUEST_PICK = 10
    private const val REQUEST_CAST = 11
    private const val REQUEST_STOP = 12
}
