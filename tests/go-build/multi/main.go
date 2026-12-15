// The directory tests/go-build compiles: two files of package main and a
// subpackage, imported by the prelude module's name.
package main

import (
	"fmt"

	"caos/sub"
)

func main() {
	fmt.Printf("main, %s and %s\n", helper(), sub.Part())
}
