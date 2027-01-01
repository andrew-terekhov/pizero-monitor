#include <stdbool.h>
// Starts sending the pointer over OUTPUT to the connected socket FD. False: not possible, paint it into the picture.
bool cursor_start(int fd, const char *output);
