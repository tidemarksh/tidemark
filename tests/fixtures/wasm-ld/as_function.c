/* a symbol the script assigns an address to, called as a function */
extern void _sdata(void);
void call_sdata(void) { _sdata(); }
