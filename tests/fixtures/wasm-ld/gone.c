/* Data in a section the script discards, and data nothing refers to. */
int gone __attribute__((section(".exit.data"))) = 1;
int unreferenced = 9;
