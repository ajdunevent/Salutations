/* Fails unless Camel's IMAP store keeps the "All" folder type, which
   Salutations needs to recognize Gmail's "All Mail" in any language.
   Lists folders from fake-gmail.py fresh, then from the cache, and checks
   "[Gmail]/All Mail" has CAMEL_FOLDER_TYPE_ALL in both.

   Usage: check-all-type DIR PORT */

#include <camel/camel.h>
#include <stdio.h>
#include <stdlib.h>

static CamelFolderInfo *
find (CamelFolderInfo *fi,
      const gchar *full_name)
{
	for (; fi; fi = fi->next) {
		CamelFolderInfo *found;

		if (g_strcmp0 (fi->full_name, full_name) == 0)
			return fi;
		found = find (fi->child, full_name);
		if (found)
			return found;
	}
	return NULL;
}

int
main (int argc,
      char **argv)
{
	CamelSession *session;
	CamelService *service;
	CamelSettings *settings;
	GError *error = NULL;
	const gchar *lists[] = { "fresh", "cached" };
	guint32 kinds[] = { CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_INFO_FAST };
	guint32 base = CAMEL_STORE_FOLDER_INFO_RECURSIVE | CAMEL_STORE_FOLDER_INFO_SUBSCRIBED | CAMEL_STORE_FOLDER_INFO_NO_VIRTUAL;
	gint failed = 0;

	if (argc != 3) {
		fprintf (stderr, "usage: %s DIR PORT\n", argv[0]);
		return 2;
	}

	camel_init (argv[1], FALSE);
	camel_provider_init ();
	session = g_object_new (CAMEL_TYPE_SESSION,
		"user-data-dir", argv[1], "user-cache-dir", argv[1], "online", TRUE, NULL);
	service = camel_session_add_service (session, "check", "imapx", CAMEL_PROVIDER_STORE, &error);
	if (!service) {
		fprintf (stderr, "check-all-type: %s\n", error->message);
		return 2;
	}
	settings = camel_service_ref_settings (service);
	g_object_set (settings, "host", "127.0.0.1", "port", atoi (argv[2]), "user", "check",
		"security-method", CAMEL_NETWORK_SECURITY_METHOD_NONE, NULL);
	g_object_unref (settings);
	camel_service_set_password (service, "check");

	if (!camel_offline_store_set_online_sync (CAMEL_OFFLINE_STORE (service), TRUE, NULL, &error)) {
		fprintf (stderr, "check-all-type: %s\n", error->message);
		return 2;
	}

	for (gint i = 0; i < 2; i++) {
		CamelFolderInfo *tree, *all;

		tree = camel_store_get_folder_info_sync (CAMEL_STORE (service), NULL, base | kinds[i], NULL, &error);
		if (error) {
			fprintf (stderr, "check-all-type: %s list: %s\n", lists[i], error->message);
			return 2;
		}
		all = find (tree, "[Gmail]/All Mail");
		if (!all || (all->flags & CAMEL_FOLDER_TYPE_MASK) != CAMEL_FOLDER_TYPE_ALL) {
			fprintf (stderr, "check-all-type: the %s folder list has no \"All\" type on \"[Gmail]/All Mail\"\n", lists[i]);
			failed = 1;
		}
		camel_folder_info_free (tree);
	}

	if (failed) {
		fprintf (stderr,
			"Camel drops the \\All folder type, which Salutations needs to recognize Gmail's \"All Mail\".\n"
			"build-aux/camel/keep-all-type.patch did not apply, or no longer fixes it: update it for this evolution-data-server.\n");
		return 1;
	}
	printf ("check-all-type: Camel keeps the \"All\" folder type\n");
	return 0;
}
