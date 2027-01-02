/* org.freedesktop.FileManager1 service for Infyae's portal (file-manager.c). */
#ifndef INFYAE_PORTAL_FILE_MANAGER_H
#define INFYAE_PORTAL_FILE_MANAGER_H

/* Claim org.freedesktop.FileManager1 when infyae-files is installed and FILE_MANAGER is
 * unset, "auto", or "infyae-files". Safe to call once at startup. */
void portal_file_manager_init(void);

/* Re-evaluate whether org.freedesktop.FileManager1 should be owned after config changes. */
void portal_file_manager_config_changed(void);

/* Release the bus name and resources on shutdown. */
void portal_file_manager_shutdown(void);

#endif
