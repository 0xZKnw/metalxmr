#ifndef METALXMR_H
#define METALXMR_H

/// Exécute une commande JSON, renvoie la réponse JSON (à libérer avec metalxmr_free). Bloquant.
char *metalxmr_call(const char *request);

/// Efface puis libère une réponse de metalxmr_call.
void metalxmr_free(char *response);

#endif
