/** The server API this app speaks; must match `torg_server::API_VERSION`. */
export const API_VERSION = 1;

/** Built as the web app for remote devices (GitHub Pages)? */
export const REMOTE_APP = import.meta.env.MODE === "pages";
