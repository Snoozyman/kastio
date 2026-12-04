// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.Manifest
import android.app.StatusBarManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.service.quicksettings.TileService
import android.view.View
import android.widget.ArrayAdapter
import android.widget.EditText
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.appcompat.widget.Toolbar
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.lifecycle.lifecycleScope
import androidx.preference.Preference
import androidx.preference.PreferenceFragmentCompat
import kotlin.time.Duration.Companion.minutes
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * The one settings screen. Long-pressing the tile, or tapping it with no
 * device chosen, opens it with the device list showing.
 */
class SettingsActivity : AppCompatActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_settings)
        val toolbar = findViewById<Toolbar>(R.id.toolbar)
        setSupportActionBar(toolbar)
        val container = findViewById<View>(R.id.settings_container)
        ViewCompat.setOnApplyWindowInsetsListener(findViewById(R.id.settings_root)) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            toolbar.setPadding(bars.left, bars.top, bars.right, 0)
            container.setPadding(bars.left, 0, bars.right, 0)
            insets
        }
        if (savedInstanceState == null) {
            val pick = intent?.action == TileService.ACTION_QS_TILE_PREFERENCES ||
                intent?.getBooleanExtra(EXTRA_PICK, false) == true
            supportFragmentManager.beginTransaction()
                .replace(R.id.settings_container, SettingsFragment().apply { arguments = Bundle().apply { putBoolean(EXTRA_PICK, pick) } })
                .commit()
        }
    }

    companion object {
        const val EXTRA_PICK = "app.kastio.sender.PICK"
    }
}

class SettingsFragment : PreferenceFragmentCompat() {
    private val request = registerForActivityResult(ActivityResultContracts.RequestPermission()) { refresh() }

    override fun onCreatePreferences(savedInstanceState: Bundle?, rootKey: String?) {
        preferenceManager.preferenceDataStore = DataStorePreferences(requireContext().settingsStore)
        setPreferencesFromResource(R.xml.preferences, rootKey)

        find("add_tile").apply {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                setSummary(R.string.pref_tile_unsupported)
            }
            setOnPreferenceClickListener { addTile(); true }
        }
        find("version").summary = BuildConfig.VERSION_NAME
        find("licences").setOnPreferenceClickListener {
            AlertDialog.Builder(requireContext())
                .setTitle(R.string.pref_licences)
                .setMessage(getString(R.string.licences_text) + getString(R.string.licences_exception))
                .setPositiveButton(android.R.string.ok, null)
                .show()
            true
        }
        find("perm_notifications").isVisible = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU

        bindUnlock()
        bindUpdates()

        val device = find("device")
        device.setOnPreferenceClickListener { showPicker(); true }
        lifecycleScope.launch {
            Devices.saved(requireContext()).collect { saved ->
                device.summary = saved?.let(::label) ?: getString(R.string.pref_device_none)
            }
        }
        if (savedInstanceState == null && arguments?.getBoolean(SettingsActivity.EXTRA_PICK) == true) showPicker()
    }

    /** The Unlock row: state, buy and restore. Hidden in builds that sell nothing. */
    private fun bindUnlock() {
        val store = Store.get(requireContext())
        find("unlock").isVisible = store.sellsUnlock
        if (!store.sellsUnlock) return
        val minutes = SessionLimit.FREE_SESSION.inWholeMinutes.toInt()
        val state = find("unlock_state")
        val buy = find("unlock_buy")
        val restore = find("unlock_restore")
        buy.setOnPreferenceClickListener { store.buy(requireActivity()); true }
        restore.setOnPreferenceClickListener {
            store.restore { unlocked ->
                activity?.runOnUiThread {
                    val text = if (unlocked) R.string.unlock_restored else R.string.unlock_not_found
                    context?.let { Toast.makeText(it, text, Toast.LENGTH_SHORT).show() }
                }
            }
            true
        }
        lifecycleScope.launch {
            store.unlocked.combine(store.price) { unlocked, price -> unlocked to price }.collect { (unlocked, price) ->
                state.summary = if (unlocked) getString(R.string.unlock_unlocked) else resources.getQuantityString(R.plurals.unlock_locked, minutes, minutes)
                buy.isVisible = !unlocked
                restore.isVisible = !unlocked
                buy.summary = price?.let { getString(R.string.pref_unlock_buy_price, it) }
                    ?: getString(R.string.pref_unlock_buy_loading)
            }
        }
    }

    /**
     * The update switch, and a newer release on the Version row. Checked when
     * the screen opens, at most once a day, so no background job is needed.
     * Hidden where the store updates the app.
     */
    private fun bindUpdates() {
        val updates = Updates.get()
        val switch = find("check_updates")
        switch.isVisible = updates.checks
        if (!updates.checks) return
        val version = find("version")
        val show = {
            lifecycleScope.launch {
                val release = updates.newer(requireContext())
                version.summary = release?.let { getString(R.string.pref_version_update, BuildConfig.VERSION_NAME, it.version) }
                    ?: BuildConfig.VERSION_NAME
                version.onPreferenceClickListener = release?.let { r ->
                    Preference.OnPreferenceClickListener {
                        // A phone without a browser just stays here.
                        runCatching { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(r.page))) }
                        true
                    }
                }
            }
        }
        // The new value is stored after this returns; read it on the next pass.
        switch.setOnPreferenceChangeListener { _, _ -> view?.post { show() }; true }
        show()
    }

    private fun label(device: Device): String {
        val kind = getString(if (device.kind == DeviceKind.LG_TV) R.string.device_kind_tv else R.string.device_kind_sink)
        return listOfNotNull(device.name, device.model ?: kind, device.host).joinToString(" · ")
    }

    /** Lists devices as they answer; searches for as long as the list is open. */
    private fun showPicker() {
        val context = requireContext()
        val found = mutableListOf<Device>()
        val adapter = ArrayAdapter<String>(context, android.R.layout.simple_list_item_1)
        var search: Job? = null
        lifecycleScope.launch {
            val saved = Devices.load(context)
            val builder = AlertDialog.Builder(context)
                .setTitle(R.string.picker_searching)
                .setAdapter(adapter) { _, which ->
                    val picked = found[which]
                    // A TV picked again keeps the key it handed out before.
                    lifecycleScope.launch {
                        val key = Devices.load(context)?.takeIf { it.id == picked.id }?.ssapKey
                        Devices.save(context, picked.copy(ssapKey = key))
                    }
                }
                .setNegativeButton(android.R.string.cancel, null)
            if (saved != null) {
                builder.setNeutralButton(R.string.picker_forget) { _, _ -> lifecycleScope.launch { Devices.save(context, null) } }
                builder.setPositiveButton(R.string.picker_rename) { _, _ -> showRename(saved) }
            }
            val dialog = builder.create()
            dialog.setOnDismissListener { search?.cancel() }
            dialog.show()
            search = lifecycleScope.launch {
                try {
                    Discovery.scan(context, 1.minutes).collect { device ->
                        if (found.none { it.id == device.id }) {
                            found += device
                            adapter.add(label(device))
                            dialog.setTitle(R.string.picker_title)
                        }
                    }
                } catch (e: java.io.IOException) {
                    // A search that cannot run finds nothing; it must not close the app.
                    android.util.Log.w("Kastio", "search failed", e)
                }
                if (found.isEmpty()) dialog.setTitle(R.string.picker_none)
            }
        }
    }

    private fun showRename(device: Device) {
        val context = requireContext()
        val input = EditText(context).apply {
            setText(device.name)
            setSingleLine()
            selectAll()
        }
        AlertDialog.Builder(context)
            .setTitle(R.string.device_rename_title)
            .setView(input)
            .setPositiveButton(android.R.string.ok) { _, _ ->
                lifecycleScope.launch { Devices.rename(context, input.text.toString()) }
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        super.onViewCreated(view, savedInstanceState)
        // The last row can scroll clear of the navigation bar.
        listView.clipToPadding = false
        ViewCompat.setOnApplyWindowInsetsListener(listView) { list, insets ->
            val bottom = insets.getInsets(WindowInsetsCompat.Type.systemBars()).bottom
            list.setPadding(list.paddingLeft, list.paddingTop, list.paddingRight, bottom)
            insets
        }
    }

    override fun onResume() {
        super.onResume()
        refresh()
    }

    private fun find(key: String): Preference = requireNotNull(findPreference(key)) { key }

    private fun refresh() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            bindPermission("perm_notifications", Manifest.permission.POST_NOTIFICATIONS)
        }
        bindPermission("perm_record_audio", Manifest.permission.RECORD_AUDIO)
    }

    private fun bindPermission(key: String, permission: String) {
        val granted = ContextCompat.checkSelfPermission(requireContext(), permission) == PackageManager.PERMISSION_GRANTED
        find(key).apply {
            setSummary(if (granted) R.string.permission_granted else R.string.permission_missing)
            setOnPreferenceClickListener {
                when {
                    granted -> Unit
                    shouldShowRequestPermissionRationale(permission) || !asked(permission) -> {
                        markAsked(permission)
                        request.launch(permission)
                    }
                    else -> startActivity(
                        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                            .setData(Uri.fromParts("package", requireContext().packageName, null)),
                    )
                }
                true
            }
        }
    }

    private fun asked(permission: String): Boolean =
        requireContext().getSharedPreferences("asked", 0).getBoolean(permission, false)

    private fun markAsked(permission: String) {
        requireContext().getSharedPreferences("asked", 0).edit { putBoolean(permission, true) }
    }

    private fun addTile() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val context = requireContext()
        context.getSystemService(StatusBarManager::class.java).requestAddTileService(
            ComponentName(context, CastTileService::class.java),
            getString(R.string.tile_label),
            Icon.createWithResource(context, R.drawable.ic_tile),
            context.mainExecutor,
        ) { }
    }
}
