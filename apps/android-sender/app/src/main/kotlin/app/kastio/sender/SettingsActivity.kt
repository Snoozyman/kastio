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
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.preference.Preference
import androidx.preference.PreferenceFragmentCompat

/** The one settings screen. */
class SettingsActivity : AppCompatActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null) {
            supportFragmentManager.beginTransaction()
                .replace(android.R.id.content, SettingsFragment())
                .commit()
        }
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
                .setMessage(R.string.licences_text)
                .setPositiveButton(android.R.string.ok, null)
                .show()
            true
        }
        find("perm_notifications").isVisible = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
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
