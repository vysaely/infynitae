/* org.freedesktop.FileManager1 service for Infynitae's portal (file-manager.c). */
#ifndef INFYNITAE_PORTAL_FILE_MANAGER_H
#define INFYNITAE_PORTAL_FILE_MANAGER_H

/* Claim org.freedesktop.FileManager1 when infynitae-files is installed and FILE_MANAGER is
 * unset, "auto", or "infynitae-files". Safe to call once at startup. */
void portal_file_manager_init(void);

/* Re-evaluate whether org.freedesktop.FileManager1 should be owned after config changes. */
void portal_file_manager_config_changed(void);

/* Release the bus name and resources on shutdown. */
void portal_file_manager_shutdown(void);

#endif
