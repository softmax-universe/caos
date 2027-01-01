$( ======================================================================== $)
$( rocaos_invariants.mm -- Zero-Placeholder Metamath Formalization of       $)
$( RoCAOS 64-Byte P=83 Rotary Cells, Unrotatable c-Prefix Mode Guards,      $)
$( F_83[i] 84-Angle Unit Rotors, Odd (2x+b) Steps, Two-Gear Ring Seals,     $)
$( the Wave 2 WAL, horizon GC, SACK and IBLT-cache guards (P11-P14),        $)
$( the Wave 3/4 cold-tier, snapshot and replication guards (P15-P17),       $)
$( and the Wave 6.4 search, delta-pin and path-history guards (P18-P20)     $)
$( ======================================================================== $)

$c |- wff ring pair solid fn $.
$c ( ) -> ~ /\ = =p =s < , > $.
$c + - * 0 1 2 4 8 16 32 42 64 83 sq $.
$c rotU rotV rotEnc app prefixTag $.
$c +s -s 0s negS pi +p -p pfst $.

$v ph ps ch $.
$v a b c d u v th inv2 s i tagA tagB l0 lm $.
$v p1 p2 $.
$v s0 s1 s2 s3 x0 x1 x2 x3 xm xn $.
$v f $.

f-ph       $f wff ph $.
f-ps       $f wff ps $.
f-ch       $f wff ch $.
f-a        $f ring a $.
f-b        $f ring b $.
f-c        $f ring c $.
f-d        $f ring d $.
f-u        $f ring u $.
f-v        $f ring v $.
f-th       $f ring th $.
f-inv2     $f ring inv2 $.
f-s        $f ring s $.
f-i        $f ring i $.
f-tagA     $f ring tagA $.
f-tagB     $f ring tagB $.
f-l0       $f ring l0 $.
f-lm       $f ring lm $.
f-p1       $f pair p1 $.
f-p2       $f pair p2 $.
f-s0       $f solid s0 $.
f-s1       $f solid s1 $.
f-s2       $f solid s2 $.
f-s3       $f solid s3 $.
f-x0       $f solid x0 $.
f-x1       $f solid x1 $.
f-x2       $f solid x2 $.
f-x3       $f solid x3 $.
f-xm       $f solid xm $.
f-xn       $f solid xn $.
f-f        $f fn f $.

$( --- 1. Syntax Constructors ---                                           $)
syn-wi           $a wff ( ph -> ps ) $.
syn-wn           $a wff ~ ph $.
syn-wa           $a wff ( ph /\ ps ) $.
syn-weq          $a wff ( a = b ) $.
syn-weqp         $a wff ( p1 =p p2 ) $.
syn-weqs         $a wff ( s1 =s s2 ) $.
syn-0            $a ring 0 $.
syn-1            $a ring 1 $.
syn-2            $a ring 2 $.
syn-4            $a ring 4 $.
syn-8            $a ring 8 $.
syn-16           $a ring 16 $.
syn-32           $a ring 32 $.
syn-42           $a ring 42 $.
syn-64           $a ring 64 $.
syn-83           $a ring 83 $.
syn-add          $a ring ( a + b ) $.
syn-sub          $a ring ( a - b ) $.
syn-neg          $a ring ( - a ) $.
syn-mul          $a ring ( a * b ) $.
syn-sq           $a ring sq ( a ) $.
syn-rotU         $a ring rotU ( inv2 , c , th ) $.
syn-rotV         $a ring rotV ( inv2 , c , th ) $.
syn-pair         $a pair < a , b > $.
syn-rotEnc       $a pair rotEnc ( inv2 , c , th ) $.
syn-app          $a ring app ( f , a ) $.
syn-prefixTag    $a ring prefixTag ( f , u , v ) $.
syn-s0           $a solid 0s $.
syn-sadd         $a solid ( s1 +s s2 ) $.
syn-ssub         $a solid ( s1 -s s2 ) $.
syn-sneg         $a solid ( negS s1 ) $.
syn-pi           $a ring pi ( s1 ) $.
syn-padd         $a pair ( p1 +p p2 ) $.
syn-psub         $a pair ( p1 -p p2 ) $.
syn-pfst         $a ring pfst ( p1 ) $.

$( --- 2. Lukasiewicz Propositional & Multi-Sorted Equational Logic ---     $)
ax-1                     $a |- ( ph -> ( ps -> ph ) ) $.
ax-2                     $a |- ( ( ph -> ( ps -> ch ) ) -> ( ( ph -> ps ) -> ( ph -> ch ) ) ) $.
ax-3                     $a |- ( ( ~ ph -> ~ ps ) -> ( ps -> ph ) ) $.
${
  ax-mp.1                $e |- ph $.
  ax-mp.2                $e |- ( ph -> ps ) $.
  ax-mp                  $a |- ps $.
$}
${
  ax-and-i.1             $e |- ph $.
  ax-and-i.2             $e |- ps $.
  ax-and-i               $a |- ( ph /\ ps ) $.
$}
ax-and-el                $a |- ( ( ph /\ ps ) -> ph ) $.
ax-and-er                $a |- ( ( ph /\ ps ) -> ps ) $.
ax-eq-refl               $a |- ( a = a ) $.
ax-eq-sym-imp            $a |- ( ( a = b ) -> ( b = a ) ) $.
ax-eq-trans-imp          $a |- ( ( a = b ) -> ( ( b = c ) -> ( a = c ) ) ) $.
${
  ax-add-cong.1          $e |- ( a = b ) $.
  ax-add-cong.2          $e |- ( c = d ) $.
  ax-add-cong            $a |- ( ( a + c ) = ( b + d ) ) $.
$}
${
  ax-mul-cong.1          $e |- ( a = b ) $.
  ax-mul-cong.2          $e |- ( c = d ) $.
  ax-mul-cong            $a |- ( ( a * c ) = ( b * d ) ) $.
$}
${
  ax-neg-cong.1          $e |- ( a = b ) $.
  ax-neg-cong            $a |- ( ( - a ) = ( - b ) ) $.
$}
${
  ax-app-cong.1          $e |- ( a = b ) $.
  ax-app-cong            $a |- ( app ( f , a ) = app ( f , b ) ) $.
$}
ax-eqp-refl              $a |- ( p1 =p p1 ) $.
${
  ax-eqp-trans.1         $e |- ( p1 =p < a , b > ) $.
  ax-eqp-trans.2         $e |- ( < a , b > =p p2 ) $.
  ax-eqp-trans           $a |- ( p1 =p p2 ) $.
$}
${
  ax-pair-cong.1         $e |- ( a = b ) $.
  ax-pair-cong.2         $e |- ( c = d ) $.
  ax-pair-cong           $a |- ( < a , c > =p < b , d > ) $.
$}
${
  ax-pfst-cong.1         $e |- ( p1 =p p2 ) $.
  ax-pfst-cong           $a |- ( pfst ( p1 ) = pfst ( p2 ) ) $.
$}
ax-eqs-refl              $a |- ( s1 =s s1 ) $.
${
  ax-eqs-sym.1           $e |- ( s1 =s s2 ) $.
  ax-eqs-sym             $a |- ( s2 =s s1 ) $.
$}
${
  ax-eqs-trans.1         $e |- ( s1 =s s2 ) $.
  ax-eqs-trans.2         $e |- ( s2 =s s3 ) $.
  ax-eqs-trans           $a |- ( s1 =s s3 ) $.
$}
${
  ax-sadd-cong.1         $e |- ( s1 =s s2 ) $.
  ax-sadd-cong.2         $e |- ( x1 =s x2 ) $.
  ax-sadd-cong           $a |- ( ( s1 +s x1 ) =s ( s2 +s x2 ) ) $.
$}
${
  ax-sneg-cong.1         $e |- ( s1 =s s2 ) $.
  ax-sneg-cong           $a |- ( ( negS s1 ) =s ( negS s2 ) ) $.
$}
${
  ax-pi-cong.1           $e |- ( s1 =s s2 ) $.
  ax-pi-cong             $a |- ( pi ( s1 ) = pi ( s2 ) ) $.
$}

$( --- 3. Textbook Commutative Ring Axioms & RoCAOS Definitions ---         $)
ax-add-comm              $a |- ( ( a + b ) = ( b + a ) ) $.
ax-add-assoc             $a |- ( ( ( a + b ) + c ) = ( a + ( b + c ) ) ) $.
ax-add-zero              $a |- ( ( a + 0 ) = a ) $.
ax-add-neg               $a |- ( ( a + ( - a ) ) = 0 ) $.
ax-mul-comm              $a |- ( ( a * b ) = ( b * a ) ) $.
ax-mul-assoc             $a |- ( ( ( a * b ) * c ) = ( a * ( b * c ) ) ) $.
ax-mul-one               $a |- ( ( a * 1 ) = a ) $.
ax-distrib               $a |- ( ( a * ( b + c ) ) = ( ( a * b ) + ( a * c ) ) ) $.
df-sub                   $a |- ( ( a - b ) = ( a + ( - b ) ) ) $.
df-2                     $a |- ( 2 = ( 1 + 1 ) ) $.
df-sq                    $a |- ( sq ( a ) = ( a * a ) ) $.
df-4                     $a |- ( 4 = ( 2 + 2 ) ) $.
df-8                     $a |- ( 8 = ( 4 + 4 ) ) $.
df-16                    $a |- ( 16 = ( 8 + 8 ) ) $.
df-32                    $a |- ( 32 = ( 16 + 16 ) ) $.
df-64                    $a |- ( 64 = ( 32 + 32 ) ) $.
df-42                    $a |- ( 42 = ( 32 + ( 8 + 2 ) ) ) $.
df-83                    $a |- ( 83 = ( 64 + ( 16 + ( 2 + 1 ) ) ) ) $.
df-rot-u                 $a |- ( rotU ( inv2 , c , th ) = ( inv2 * ( c + th ) ) ) $.
df-rot-v                 $a |- ( rotV ( inv2 , c , th ) = ( inv2 * ( c - th ) ) ) $.
df-rot-enc               $a |- ( rotEnc ( inv2 , c , th ) =p < rotU ( inv2 , c , th ) , rotV ( inv2 , c , th ) > ) $.
df-prefix-tag            $a |- ( prefixTag ( f , u , v ) = app ( f , ( u + v ) ) ) $.
ax-sadd-comm             $a |- ( ( s1 +s s2 ) =s ( s2 +s s1 ) ) $.
ax-sadd-assoc            $a |- ( ( ( s1 +s s2 ) +s s3 ) =s ( s1 +s ( s2 +s s3 ) ) ) $.
ax-sadd-zero             $a |- ( ( s1 +s 0s ) =s s1 ) $.
ax-sadd-neg              $a |- ( ( s1 +s ( negS s1 ) ) =s 0s ) $.
df-ssub                  $a |- ( ( s1 -s s2 ) =s ( s1 +s ( negS s2 ) ) ) $.
ax-pi-add                $a |- ( pi ( ( s1 +s s2 ) ) = ( pi ( s1 ) + pi ( s2 ) ) ) $.
df-padd                  $a |- ( ( < a , b > +p < c , d > ) =p < ( a + c ) , ( b + d ) > ) $.
df-psub                  $a |- ( ( < a , b > -p < c , d > ) =p < ( a - c ) , ( b - d ) > ) $.
df-pfst                  $a |- ( pfst ( < a , b > ) = a ) $.

$( --- 4. Foundational Propositional & Commutative-Ring Lemmas ---          $)
$( Propositional identity `ph -> ph` from ax-1, ax-2.                       $)
lem-id $p |- ( ph -> ph ) $=
  f-ph f-ph f-ph syn-wi syn-wi f-ph f-ph syn-wi f-ph f-ph ax-1 f-ph f-ph
  f-ph syn-wi f-ph syn-wi syn-wi f-ph f-ph f-ph syn-wi syn-wi f-ph f-ph
  syn-wi syn-wi f-ph f-ph f-ph syn-wi ax-1 f-ph f-ph f-ph syn-wi f-ph
  ax-2 ax-mp ax-mp $.

$( Hypothetical syllogism.                                                  $)
${
  lem-syl.1              $e |- ( ph -> ps ) $.
  lem-syl.2              $e |- ( ps -> ch ) $.
  lem-syl $p |- ( ph -> ch ) $=
    f-ph f-ps syn-wi f-ph f-ch syn-wi lem-syl.1 f-ph f-ps f-ch syn-wi
    syn-wi f-ph f-ps syn-wi f-ph f-ch syn-wi syn-wi f-ps f-ch syn-wi f-ph
    f-ps f-ch syn-wi syn-wi lem-syl.2 f-ps f-ch syn-wi f-ph ax-1 ax-mp
    f-ph f-ps f-ch ax-2 ax-mp ax-mp $.
$}

$( Double-negation elimination `~ ~ ph -> ph`.                              $)
lem-notnotr $p |- ( ~ ~ ph -> ph ) $=
  f-ph syn-wn syn-wn f-ph syn-wn syn-wn syn-wi f-ph syn-wn syn-wn f-ph
  syn-wi f-ph syn-wn syn-wn lem-id f-ph syn-wn syn-wn f-ph syn-wn syn-wn
  f-ph syn-wi syn-wi f-ph syn-wn syn-wn f-ph syn-wn syn-wn syn-wi f-ph
  syn-wn syn-wn f-ph syn-wi syn-wi f-ph syn-wn syn-wn f-ph syn-wn f-ph
  syn-wn syn-wn syn-wn syn-wi f-ph syn-wn syn-wn f-ph syn-wi f-ph syn-wn
  syn-wn f-ph syn-wn syn-wn syn-wn syn-wn f-ph syn-wn syn-wn syn-wi f-ph
  syn-wn f-ph syn-wn syn-wn syn-wn syn-wi f-ph syn-wn syn-wn f-ph syn-wn
  syn-wn syn-wn syn-wn ax-1 f-ph syn-wn syn-wn syn-wn f-ph syn-wn ax-3
  lem-syl f-ph f-ph syn-wn syn-wn ax-3 lem-syl f-ph syn-wn syn-wn f-ph
  syn-wn syn-wn f-ph ax-2 ax-mp ax-mp $.

$( Double-negation introduction `ph -> ~ ~ ph`.                             $)
lem-notnot1 $p |- ( ph -> ~ ~ ph ) $=
  f-ph syn-wn syn-wn syn-wn f-ph syn-wn syn-wi f-ph f-ph syn-wn syn-wn
  syn-wi f-ph syn-wn lem-notnotr f-ph syn-wn syn-wn f-ph ax-3 ax-mp $.

$( Modus Tollens derived purely from Lukasiewicz ax-1..3.                   $)
${
  lem-mt.1               $e |- ~ ps $.
  lem-mt.2               $e |- ( ph -> ps ) $.
  lem-mt $p |- ~ ph $=
    f-ps syn-wn f-ph syn-wn lem-mt.1 f-ph syn-wn syn-wn f-ps syn-wn syn-wn
    syn-wi f-ps syn-wn f-ph syn-wn syn-wi f-ph syn-wn syn-wn f-ph f-ps
    syn-wn syn-wn f-ph lem-notnotr f-ph f-ps f-ps syn-wn syn-wn lem-mt.2
    f-ps lem-notnot1 lem-syl lem-syl f-ph syn-wn f-ps syn-wn ax-3 ax-mp
    ax-mp $.
$}

$( Rule form of ring equality symmetry.                                     $)
${
  lem-eq-sym.1           $e |- ( a = b ) $.
  lem-eq-sym $p |- ( b = a ) $=
    f-a f-b syn-weq f-b f-a syn-weq lem-eq-sym.1 f-a f-b ax-eq-sym-imp
    ax-mp $.
$}

$( Rule form of ring equality transitivity.                                 $)
${
  lem-eq-trans.1         $e |- ( a = b ) $.
  lem-eq-trans.2         $e |- ( b = c ) $.
  lem-eq-trans $p |- ( a = c ) $=
    f-b f-c syn-weq f-a f-c syn-weq lem-eq-trans.2 f-a f-b syn-weq f-b f-c
    syn-weq f-a f-c syn-weq syn-wi lem-eq-trans.1 f-a f-b f-c
    ax-eq-trans-imp ax-mp ax-mp $.
$}

$( Subtraction congruence.                                                  $)
${
  lem-sub-cong.1         $e |- ( a = b ) $.
  lem-sub-cong.2         $e |- ( c = d ) $.
  lem-sub-cong $p |- ( ( a - c ) = ( b - d ) ) $=
    f-a f-c syn-sub f-b f-d syn-neg syn-add f-b f-d syn-sub f-a f-c
    syn-sub f-a f-c syn-neg syn-add f-b f-d syn-neg syn-add f-a f-c df-sub
    f-a f-b f-c syn-neg f-d syn-neg lem-sub-cong.1 f-c f-d lem-sub-cong.2
    ax-neg-cong ax-add-cong lem-eq-trans f-b f-d syn-sub f-b f-d syn-neg
    syn-add f-b f-d df-sub lem-eq-sym lem-eq-trans $.
$}

$( Square congruence.                                                       $)
${
  lem-sq-cong.1          $e |- ( a = b ) $.
  lem-sq-cong $p |- ( sq ( a ) = sq ( b ) ) $=
    f-a syn-sq f-b f-b syn-mul f-b syn-sq f-a syn-sq f-a f-a syn-mul f-b
    f-b syn-mul f-a df-sq f-a f-b f-a f-b lem-sq-cong.1 lem-sq-cong.1
    ax-mul-cong lem-eq-trans f-b syn-sq f-b f-b syn-mul f-b df-sq
    lem-eq-sym lem-eq-trans $.
$}

$( Left additive identity `0 + a = a`.                                      $)
lem-zero-add $p |- ( ( 0 + a ) = a ) $=
  syn-0 f-a syn-add f-a syn-0 syn-add f-a syn-0 f-a ax-add-comm f-a
  ax-add-zero lem-eq-trans $.

$( Left additive inverse `(- a) + a = 0`.                                   $)
lem-neg-add $p |- ( ( ( - a ) + a ) = 0 ) $=
  f-a syn-neg f-a syn-add f-a f-a syn-neg syn-add syn-0 f-a syn-neg f-a
  ax-add-comm f-a ax-add-neg lem-eq-trans $.

$( Left multiplicative identity `1 * a = a`.                                $)
lem-one-mul $p |- ( ( 1 * a ) = a ) $=
  syn-1 f-a syn-mul f-a syn-1 syn-mul f-a syn-1 f-a ax-mul-comm f-a
  ax-mul-one lem-eq-trans $.

$( Right distributivity `(a + b) * c = (a * c) + (b * c)`.                  $)
lem-distrib-r $p |- ( ( ( a + b ) * c ) = ( ( a * c ) + ( b * c ) ) ) $=
  f-a f-b syn-add f-c syn-mul f-c f-a syn-mul f-c f-b syn-mul syn-add
  f-a f-c syn-mul f-b f-c syn-mul syn-add f-a f-b syn-add f-c syn-mul
  f-c f-a f-b syn-add syn-mul f-c f-a syn-mul f-c f-b syn-mul syn-add
  f-a f-b syn-add f-c ax-mul-comm f-c f-a f-b ax-distrib lem-eq-trans
  f-c f-a syn-mul f-a f-c syn-mul f-c f-b syn-mul f-b f-c syn-mul f-c
  f-a ax-mul-comm f-c f-b ax-mul-comm ax-add-cong lem-eq-trans $.

$( Left-commutativity of addition `a + (b + c) = b + (a + c)`.              $)
lem-add-left-comm $p |- ( ( a + ( b + c ) ) = ( b + ( a + c ) ) ) $=
  f-a f-b f-c syn-add syn-add f-b f-a syn-add f-c syn-add f-b f-a f-c
  syn-add syn-add f-a f-b f-c syn-add syn-add f-a f-b syn-add f-c
  syn-add f-b f-a syn-add f-c syn-add f-a f-b syn-add f-c syn-add f-a
  f-b f-c syn-add syn-add f-a f-b f-c ax-add-assoc lem-eq-sym f-a f-b
  syn-add f-b f-a syn-add f-c f-c f-a f-b ax-add-comm f-c ax-eq-refl
  ax-add-cong lem-eq-trans f-b f-a f-c ax-add-assoc lem-eq-trans $.

$( Left-commutativity of multiplication `a * (b * c) = b * (a * c)`.        $)
lem-mul-left-comm $p |- ( ( a * ( b * c ) ) = ( b * ( a * c ) ) ) $=
  f-a f-b f-c syn-mul syn-mul f-b f-a syn-mul f-c syn-mul f-b f-a f-c
  syn-mul syn-mul f-a f-b f-c syn-mul syn-mul f-a f-b syn-mul f-c
  syn-mul f-b f-a syn-mul f-c syn-mul f-a f-b syn-mul f-c syn-mul f-a
  f-b f-c syn-mul syn-mul f-a f-b f-c ax-mul-assoc lem-eq-sym f-a f-b
  syn-mul f-b f-a syn-mul f-c f-c f-a f-b ax-mul-comm f-c ax-eq-refl
  ax-mul-cong lem-eq-trans f-b f-a f-c ax-mul-assoc lem-eq-trans $.

$( Head cancellation `a + ((- a) + b) = b`.                                 $)
lem-cancel-head-pn $p |- ( ( a + ( ( - a ) + b ) ) = b ) $=
  f-a f-a syn-neg f-b syn-add syn-add syn-0 f-b syn-add f-b f-a f-a
  syn-neg f-b syn-add syn-add f-a f-a syn-neg syn-add f-b syn-add syn-0
  f-b syn-add f-a f-a syn-neg syn-add f-b syn-add f-a f-a syn-neg f-b
  syn-add syn-add f-a f-a syn-neg f-b ax-add-assoc lem-eq-sym f-a f-a
  syn-neg syn-add syn-0 f-b f-b f-a ax-add-neg f-b ax-eq-refl
  ax-add-cong lem-eq-trans f-b lem-zero-add lem-eq-trans $.

$( Head cancellation `(- a) + (a + b) = b`.                                 $)
lem-cancel-head-np $p |- ( ( ( - a ) + ( a + b ) ) = b ) $=
  f-a syn-neg f-a f-b syn-add syn-add syn-0 f-b syn-add f-b f-a syn-neg
  f-a f-b syn-add syn-add f-a syn-neg f-a syn-add f-b syn-add syn-0 f-b
  syn-add f-a syn-neg f-a syn-add f-b syn-add f-a syn-neg f-a f-b
  syn-add syn-add f-a syn-neg f-a f-b ax-add-assoc lem-eq-sym f-a
  syn-neg f-a syn-add syn-0 f-b f-b f-a lem-neg-add f-b ax-eq-refl
  ax-add-cong lem-eq-trans f-b lem-zero-add lem-eq-trans $.

$( Right additive cancellation `(a + b) = (c + b) => a = c`.                $)
${
  lem-add-cancel-r.1     $e |- ( ( a + b ) = ( c + b ) ) $.
  lem-add-cancel-r $p |- ( a = c ) $=
    f-a f-c syn-0 syn-add f-c f-a f-c f-b f-b syn-neg syn-add syn-add f-c
    syn-0 syn-add f-a f-c f-b syn-add f-b syn-neg syn-add f-c f-b f-b
    syn-neg syn-add syn-add f-a f-a f-b syn-add f-b syn-neg syn-add f-c
    f-b syn-add f-b syn-neg syn-add f-a f-a f-b f-b syn-neg syn-add
    syn-add f-a f-b syn-add f-b syn-neg syn-add f-a f-a syn-0 syn-add f-a
    f-b f-b syn-neg syn-add syn-add f-a syn-0 syn-add f-a f-a ax-add-zero
    lem-eq-sym f-a f-a syn-0 f-b f-b syn-neg syn-add f-a ax-eq-refl f-b
    f-b syn-neg syn-add syn-0 f-b ax-add-neg lem-eq-sym ax-add-cong
    lem-eq-trans f-a f-b syn-add f-b syn-neg syn-add f-a f-b f-b syn-neg
    syn-add syn-add f-a f-b f-b syn-neg ax-add-assoc lem-eq-sym
    lem-eq-trans f-a f-b syn-add f-c f-b syn-add f-b syn-neg f-b syn-neg
    lem-add-cancel-r.1 f-b syn-neg ax-eq-refl ax-add-cong lem-eq-trans f-c
    f-b f-b syn-neg ax-add-assoc lem-eq-trans f-c f-c f-b f-b syn-neg
    syn-add syn-0 f-c ax-eq-refl f-b ax-add-neg ax-add-cong lem-eq-trans
    f-c ax-add-zero lem-eq-trans $.
$}

$( Right zero annihilation `a * 0 = 0`.                                     $)
lem-mul-zero $p |- ( ( a * 0 ) = 0 ) $=
  f-a syn-0 syn-mul f-a syn-0 syn-mul syn-0 f-a syn-0 syn-mul f-a syn-0
  syn-mul syn-add f-a syn-0 syn-mul syn-0 f-a syn-0 syn-mul syn-add f-a
  syn-0 syn-mul f-a syn-0 syn-mul syn-add f-a syn-0 syn-0 syn-add
  syn-mul f-a syn-0 syn-mul f-a syn-0 syn-0 syn-add syn-mul f-a syn-0
  syn-mul f-a syn-0 syn-mul syn-add f-a syn-0 syn-0 ax-distrib
  lem-eq-sym f-a f-a syn-0 syn-0 syn-add syn-0 f-a ax-eq-refl syn-0
  ax-add-zero ax-mul-cong lem-eq-trans syn-0 f-a syn-0 syn-mul syn-add
  f-a syn-0 syn-mul f-a syn-0 syn-mul lem-zero-add lem-eq-sym
  lem-eq-trans lem-add-cancel-r $.

$( Left zero annihilation `0 * a = 0`.                                      $)
lem-zero-mul $p |- ( ( 0 * a ) = 0 ) $=
  syn-0 f-a syn-mul f-a syn-0 syn-mul syn-0 syn-0 f-a ax-mul-comm f-a
  lem-mul-zero lem-eq-trans $.

$( Uniqueness of additive inverse `(a + b) = 0 => a = (- b)`.               $)
${
  lem-neg-unique.1       $e |- ( ( a + b ) = 0 ) $.
  lem-neg-unique $p |- ( a = ( - b ) ) $=
    f-a f-b f-b syn-neg f-a f-b syn-add syn-0 f-b syn-neg f-b syn-add
    lem-neg-unique.1 f-b syn-neg f-b syn-add syn-0 f-b lem-neg-add
    lem-eq-sym lem-eq-trans lem-add-cancel-r $.
$}

$( Zero is its own additive inverse `(- 0) = 0`.                            $)
lem-neg-zero $p |- ( ( - 0 ) = 0 ) $=
  syn-0 syn-0 syn-neg syn-0 syn-0 syn-0 ax-add-zero lem-neg-unique
  lem-eq-sym $.

$( Double additive inverse `(- (- a)) = a`.                                 $)
lem-neg-neg $p |- ( ( - ( - a ) ) = a ) $=
  f-a f-a syn-neg syn-neg f-a f-a syn-neg f-a ax-add-neg lem-neg-unique
  lem-eq-sym $.

$( Right sign extraction `a * (- b) = - (a * b)`.                           $)
lem-mul-neg-r $p |- ( ( a * ( - b ) ) = ( - ( a * b ) ) ) $=
  f-a f-b syn-neg syn-mul f-a f-b syn-mul f-a f-b syn-neg syn-mul f-a
  f-b syn-mul syn-add f-a syn-0 syn-mul syn-0 f-a f-b syn-neg syn-mul
  f-a f-b syn-mul syn-add f-a f-b syn-neg f-b syn-add syn-mul f-a syn-0
  syn-mul f-a f-b syn-neg f-b syn-add syn-mul f-a f-b syn-neg syn-mul
  f-a f-b syn-mul syn-add f-a f-b syn-neg f-b ax-distrib lem-eq-sym f-a
  f-a f-b syn-neg f-b syn-add syn-0 f-a ax-eq-refl f-b lem-neg-add
  ax-mul-cong lem-eq-trans f-a lem-mul-zero lem-eq-trans lem-neg-unique $.

$( Left sign extraction `(- a) * b = - (a * b)`.                            $)
lem-mul-neg-l $p |- ( ( ( - a ) * b ) = ( - ( a * b ) ) ) $=
  f-a syn-neg f-b syn-mul f-b f-a syn-mul syn-neg f-a f-b syn-mul
  syn-neg f-a syn-neg f-b syn-mul f-b f-a syn-neg syn-mul f-b f-a
  syn-mul syn-neg f-a syn-neg f-b ax-mul-comm f-b f-a lem-mul-neg-r
  lem-eq-trans f-b f-a syn-mul f-a f-b syn-mul f-b f-a ax-mul-comm
  ax-neg-cong lem-eq-trans $.

$( Sign cancellation `(- a) * (- b) = a * b`.                               $)
lem-neg-mul-neg $p |- ( ( ( - a ) * ( - b ) ) = ( a * b ) ) $=
  f-a syn-neg f-b syn-neg syn-mul f-a f-b syn-mul syn-neg syn-neg f-a
  f-b syn-mul f-a syn-neg f-b syn-neg syn-mul f-a f-b syn-neg syn-mul
  syn-neg f-a f-b syn-mul syn-neg syn-neg f-a f-b syn-neg lem-mul-neg-l
  f-a f-b syn-neg syn-mul f-a f-b syn-mul syn-neg f-a f-b lem-mul-neg-r
  ax-neg-cong lem-eq-trans f-a f-b syn-mul lem-neg-neg lem-eq-trans $.

$( Negation distributes over addition `- (a + b) = (- a) + (- b)`.          $)
lem-neg-distrib $p |- ( ( - ( a + b ) ) = ( ( - a ) + ( - b ) ) ) $=
  f-a syn-neg f-b syn-neg syn-add f-a f-b syn-add syn-neg f-a syn-neg
  f-b syn-neg syn-add f-a f-b syn-add f-a syn-neg f-b syn-neg syn-add
  f-a f-b syn-add syn-add f-a syn-neg f-a syn-add syn-0 f-a syn-neg f-b
  syn-neg syn-add f-a f-b syn-add syn-add f-a syn-neg f-b syn-neg f-a
  f-b syn-add syn-add syn-add f-a syn-neg f-a syn-add f-a syn-neg f-b
  syn-neg f-a f-b syn-add ax-add-assoc f-a syn-neg f-a syn-neg f-b
  syn-neg f-a f-b syn-add syn-add f-a f-a syn-neg ax-eq-refl f-b syn-neg
  f-a f-b syn-add syn-add f-a f-b syn-neg f-b syn-add syn-add f-a f-b
  syn-neg f-a f-b lem-add-left-comm f-a f-b syn-neg f-b syn-add syn-add
  f-a syn-0 syn-add f-a f-a f-a f-b syn-neg f-b syn-add syn-0 f-a
  ax-eq-refl f-b lem-neg-add ax-add-cong f-a ax-add-zero lem-eq-trans
  lem-eq-trans ax-add-cong lem-eq-trans f-a lem-neg-add lem-eq-trans
  lem-neg-unique lem-eq-sym $.

$( --- 5. Family 1: Exact Rotary Bijection & Concrete P=83 Instantiation --- $)
$( Universal ring identity `rotU(inv2, c, th) + rotV(inv2, c, th) = (2 * inv2) * c`. $)
lem-rotary-sum-poly $p |- ( ( rotU ( inv2 , c , th ) + rotV ( inv2 , c , th ) ) = ( ( 2 * inv2 ) * c ) ) $=
  f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-add f-inv2 f-c
  f-th syn-add syn-mul f-inv2 f-c f-th syn-sub syn-mul syn-add syn-2
  f-inv2 syn-mul f-c syn-mul f-c f-th f-inv2 syn-rotU f-inv2 f-c f-th
  syn-add syn-mul f-c f-th f-inv2 syn-rotV f-inv2 f-c f-th syn-sub
  syn-mul f-c f-th f-inv2 df-rot-u f-c f-th f-inv2 df-rot-v ax-add-cong
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th syn-sub syn-mul
  syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-add syn-2 f-inv2
  syn-mul f-c syn-mul f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th
  syn-sub syn-mul syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add
  f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add syn-add f-c
  f-inv2 syn-mul f-c f-inv2 syn-mul syn-add f-inv2 f-c f-th syn-add
  syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-c f-th
  syn-sub syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th syn-add syn-mul f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-inv2 f-c f-th
  syn-add f-c f-th syn-add f-inv2 ax-eq-refl f-c f-th syn-add f-c f-th
  syn-add f-c f-th syn-add f-c f-c f-th f-th f-c ax-eq-refl f-th
  ax-eq-refl ax-add-cong f-c f-th syn-add ax-eq-refl lem-eq-trans
  ax-mul-cong f-inv2 f-c f-th syn-add syn-mul f-c f-inv2 syn-mul f-inv2
  f-th syn-mul syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c syn-mul f-inv2 f-th syn-mul
  syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-c f-th
  ax-distrib f-inv2 f-c syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul f-inv2 f-c ax-mul-comm f-inv2 f-th syn-mul
  ax-eq-refl ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th
  syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-inv2 f-c f-th
  syn-sub syn-mul f-inv2 f-c f-th syn-neg syn-add syn-mul f-c f-inv2
  syn-mul f-inv2 f-th syn-mul syn-neg syn-add f-inv2 f-inv2 f-c f-th
  syn-sub f-c f-th syn-neg syn-add f-inv2 ax-eq-refl f-c f-th syn-sub
  f-c f-th syn-neg syn-add f-c f-th syn-neg syn-add f-c f-th syn-sub f-c
  f-th syn-neg syn-add f-c f-th syn-neg syn-add f-c f-th df-sub f-c f-c
  f-th syn-neg f-th syn-neg f-c ax-eq-refl f-th syn-neg f-th syn-neg
  f-th syn-neg f-th f-th f-th ax-eq-refl ax-neg-cong f-th syn-neg
  ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-c f-th syn-neg
  syn-add ax-eq-refl lem-eq-trans ax-mul-cong f-inv2 f-c f-th syn-neg
  syn-add syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add
  f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add f-inv2 f-c f-th
  syn-neg syn-add syn-mul f-inv2 f-c syn-mul f-inv2 f-th syn-neg syn-mul
  syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add f-inv2
  f-c f-th syn-neg ax-distrib f-inv2 f-c syn-mul f-c f-inv2 syn-mul
  f-inv2 f-th syn-neg syn-mul f-inv2 f-th syn-mul syn-neg f-inv2 f-c
  ax-mul-comm f-inv2 f-th syn-neg syn-mul f-inv2 f-th syn-mul syn-neg
  f-inv2 f-th syn-mul syn-neg f-inv2 f-th lem-mul-neg-r f-inv2 f-th
  syn-mul f-inv2 f-th syn-mul f-inv2 f-th syn-mul ax-eq-refl ax-neg-cong
  lem-eq-trans ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th
  syn-mul syn-neg syn-add ax-eq-refl lem-eq-trans lem-eq-trans
  ax-add-cong f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-c f-inv2
  syn-mul f-inv2 f-th syn-mul syn-neg syn-add syn-add f-c f-inv2 syn-mul
  f-c f-inv2 syn-mul syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul
  syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-c f-inv2
  syn-mul f-inv2 f-th syn-mul syn-neg syn-add syn-add f-c f-inv2 syn-mul
  f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg
  syn-add syn-add syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-add
  f-c f-inv2 syn-mul f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th
  syn-mul syn-neg syn-add ax-add-assoc f-c f-inv2 syn-mul f-c f-inv2
  syn-mul f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  syn-neg syn-add syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul
  ax-eq-refl f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  syn-neg syn-add syn-add f-c f-inv2 syn-mul syn-0 syn-add f-c f-inv2
  syn-mul f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  syn-neg syn-add syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul f-inv2
  f-th syn-mul syn-neg syn-add syn-add f-c f-inv2 syn-mul syn-0 syn-add
  f-inv2 f-th syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg
  lem-add-left-comm f-c f-inv2 syn-mul f-c f-inv2 syn-mul f-inv2 f-th
  syn-mul f-inv2 f-th syn-mul syn-neg syn-add syn-0 f-c f-inv2 syn-mul
  ax-eq-refl f-inv2 f-th syn-mul ax-add-neg ax-add-cong lem-eq-trans f-c
  f-inv2 syn-mul ax-add-zero lem-eq-trans ax-add-cong lem-eq-trans f-c
  f-inv2 syn-mul f-c f-inv2 syn-mul syn-add ax-eq-refl lem-eq-trans
  lem-eq-trans syn-2 f-inv2 syn-mul f-c syn-mul f-c f-inv2 syn-mul f-c
  f-inv2 syn-mul syn-add syn-2 f-inv2 syn-mul f-c syn-mul f-inv2 f-inv2
  syn-add f-c syn-mul f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-add
  syn-2 f-inv2 syn-mul f-inv2 f-inv2 syn-add f-c f-c syn-2 f-inv2
  syn-mul syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add syn-2
  syn-1 syn-1 syn-add f-inv2 f-inv2 df-2 f-inv2 ax-eq-refl ax-mul-cong
  syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add f-inv2 f-inv2
  syn-add syn-1 syn-1 syn-add f-inv2 syn-mul syn-1 f-inv2 syn-mul syn-1
  f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-add syn-1 syn-1 f-inv2
  lem-distrib-r syn-1 f-inv2 syn-mul f-inv2 syn-1 f-inv2 syn-mul f-inv2
  f-inv2 lem-one-mul f-inv2 lem-one-mul ax-add-cong lem-eq-trans f-inv2
  f-inv2 syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-c ax-eq-refl
  ax-mul-cong f-inv2 f-inv2 syn-add f-c syn-mul f-c f-inv2 syn-mul f-c
  f-inv2 syn-mul syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-add
  f-inv2 f-inv2 syn-add f-c syn-mul f-inv2 f-c syn-mul f-inv2 f-c
  syn-mul syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-add f-inv2
  f-inv2 f-c lem-distrib-r f-inv2 f-c syn-mul f-c f-inv2 syn-mul f-inv2
  f-c syn-mul f-c f-inv2 syn-mul f-inv2 f-c ax-mul-comm f-inv2 f-c
  ax-mul-comm ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-c f-inv2
  syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans lem-eq-sym
  lem-eq-trans lem-eq-trans $.

$( Universal ring identity `rotU(inv2, c, th) - rotV(inv2, c, th) = (2 * inv2) * th`. $)
lem-rotary-diff-poly $p |- ( ( rotU ( inv2 , c , th ) - rotV ( inv2 , c , th ) ) = ( ( 2 * inv2 ) * th ) ) $=
  f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-sub f-inv2 f-c
  f-th syn-add syn-mul f-inv2 f-c f-th syn-sub syn-mul syn-sub syn-2
  f-inv2 syn-mul f-th syn-mul f-c f-th f-inv2 syn-rotU f-inv2 f-c f-th
  syn-add syn-mul f-c f-th f-inv2 syn-rotV f-inv2 f-c f-th syn-sub
  syn-mul f-c f-th f-inv2 df-rot-u f-c f-th f-inv2 df-rot-v lem-sub-cong
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th syn-sub syn-mul
  syn-sub f-inv2 f-th syn-mul f-inv2 f-th syn-mul syn-add syn-2 f-inv2
  syn-mul f-th syn-mul f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th
  syn-sub syn-mul syn-sub f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add
  f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul syn-add syn-add f-inv2
  f-th syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-c f-th syn-add
  syn-mul f-inv2 f-c f-th syn-sub syn-mul syn-sub f-inv2 f-c f-th
  syn-add syn-mul f-inv2 f-c f-th syn-sub syn-mul syn-neg syn-add f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-c f-inv2 syn-mul syn-neg
  f-inv2 f-th syn-mul syn-add syn-add f-inv2 f-c f-th syn-add syn-mul
  f-inv2 f-c f-th syn-sub syn-mul df-sub f-inv2 f-c f-th syn-add syn-mul
  f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-c f-th syn-sub
  syn-mul syn-neg f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul syn-add
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c f-th syn-add syn-mul f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-inv2 f-c f-th
  syn-add f-c f-th syn-add f-inv2 ax-eq-refl f-c f-th syn-add f-c f-th
  syn-add f-c f-th syn-add f-c f-c f-th f-th f-c ax-eq-refl f-th
  ax-eq-refl ax-add-cong f-c f-th syn-add ax-eq-refl lem-eq-trans
  ax-mul-cong f-inv2 f-c f-th syn-add syn-mul f-c f-inv2 syn-mul f-inv2
  f-th syn-mul syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add
  f-inv2 f-c f-th syn-add syn-mul f-inv2 f-c syn-mul f-inv2 f-th syn-mul
  syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-inv2 f-c f-th
  ax-distrib f-inv2 f-c syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul f-inv2 f-c ax-mul-comm f-inv2 f-th syn-mul
  ax-eq-refl ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th
  syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-inv2 f-c f-th
  syn-sub syn-mul syn-neg f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg
  syn-add syn-neg f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul syn-add
  f-inv2 f-c f-th syn-sub syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  syn-neg syn-add f-inv2 f-c f-th syn-sub syn-mul f-inv2 f-c f-th
  syn-neg syn-add syn-mul f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg
  syn-add f-inv2 f-inv2 f-c f-th syn-sub f-c f-th syn-neg syn-add f-inv2
  ax-eq-refl f-c f-th syn-sub f-c f-th syn-neg syn-add f-c f-th syn-neg
  syn-add f-c f-th syn-sub f-c f-th syn-neg syn-add f-c f-th syn-neg
  syn-add f-c f-th df-sub f-c f-c f-th syn-neg f-th syn-neg f-c
  ax-eq-refl f-th syn-neg f-th syn-neg f-th syn-neg f-th f-th f-th
  ax-eq-refl ax-neg-cong f-th syn-neg ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans f-c f-th syn-neg syn-add ax-eq-refl
  lem-eq-trans ax-mul-cong f-inv2 f-c f-th syn-neg syn-add syn-mul f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add f-c f-inv2 syn-mul
  f-inv2 f-th syn-mul syn-neg syn-add f-inv2 f-c f-th syn-neg syn-add
  syn-mul f-inv2 f-c syn-mul f-inv2 f-th syn-neg syn-mul syn-add f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add f-inv2 f-c f-th
  syn-neg ax-distrib f-inv2 f-c syn-mul f-c f-inv2 syn-mul f-inv2 f-th
  syn-neg syn-mul f-inv2 f-th syn-mul syn-neg f-inv2 f-c ax-mul-comm
  f-inv2 f-th syn-neg syn-mul f-inv2 f-th syn-mul syn-neg f-inv2 f-th
  syn-mul syn-neg f-inv2 f-th lem-mul-neg-r f-inv2 f-th syn-mul f-inv2
  f-th syn-mul f-inv2 f-th syn-mul ax-eq-refl ax-neg-cong lem-eq-trans
  ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th syn-mul
  syn-neg syn-add ax-eq-refl lem-eq-trans lem-eq-trans ax-neg-cong f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul syn-neg syn-add syn-neg f-c f-inv2
  syn-mul syn-neg f-inv2 f-th syn-mul syn-neg syn-neg syn-add f-c f-inv2
  syn-mul syn-neg f-inv2 f-th syn-mul syn-add f-c f-inv2 syn-mul f-inv2
  f-th syn-mul syn-neg lem-neg-distrib f-c f-inv2 syn-mul syn-neg f-c
  f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul syn-neg syn-neg f-inv2 f-th
  syn-mul f-c f-inv2 syn-mul syn-neg ax-eq-refl f-inv2 f-th syn-mul
  lem-neg-neg ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-c f-inv2
  syn-mul syn-neg f-inv2 f-th syn-mul syn-add syn-add f-c f-inv2 syn-mul
  f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul f-inv2 f-th syn-mul
  syn-add syn-add syn-add f-inv2 f-th syn-mul f-inv2 f-th syn-mul
  syn-add f-c f-inv2 syn-mul f-inv2 f-th syn-mul syn-add f-c f-inv2
  syn-mul syn-neg f-inv2 f-th syn-mul syn-add syn-add f-c f-inv2 syn-mul
  f-inv2 f-th syn-mul f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul
  syn-add syn-add syn-add f-c f-inv2 syn-mul f-c f-inv2 syn-mul syn-neg
  f-inv2 f-th syn-mul f-inv2 f-th syn-mul syn-add syn-add syn-add f-c
  f-inv2 syn-mul f-inv2 f-th syn-mul f-c f-inv2 syn-mul syn-neg f-inv2
  f-th syn-mul syn-add ax-add-assoc f-c f-inv2 syn-mul f-c f-inv2
  syn-mul f-inv2 f-th syn-mul f-c f-inv2 syn-mul syn-neg f-inv2 f-th
  syn-mul syn-add syn-add f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul syn-add syn-add f-c f-inv2 syn-mul ax-eq-refl
  f-inv2 f-th syn-mul f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul
  syn-add syn-add f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul f-inv2
  f-th syn-mul syn-add syn-add f-c f-inv2 syn-mul syn-neg f-inv2 f-th
  syn-mul f-inv2 f-th syn-mul syn-add syn-add f-inv2 f-th syn-mul f-c
  f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul lem-add-left-comm f-c
  f-inv2 syn-mul syn-neg f-c f-inv2 syn-mul syn-neg f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul syn-add f-inv2 f-th syn-mul f-inv2 f-th syn-mul
  syn-add f-c f-inv2 syn-mul syn-neg ax-eq-refl f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul syn-add ax-eq-refl ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans f-c f-inv2 syn-mul f-inv2 f-th syn-mul f-inv2
  f-th syn-mul syn-add lem-cancel-head-pn lem-eq-trans lem-eq-trans
  syn-2 f-inv2 syn-mul f-th syn-mul f-inv2 f-th syn-mul f-inv2 f-th
  syn-mul syn-add syn-2 f-inv2 syn-mul f-th syn-mul f-inv2 f-inv2
  syn-add f-th syn-mul f-inv2 f-th syn-mul f-inv2 f-th syn-mul syn-add
  syn-2 f-inv2 syn-mul f-inv2 f-inv2 syn-add f-th f-th syn-2 f-inv2
  syn-mul syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add syn-2
  syn-1 syn-1 syn-add f-inv2 f-inv2 df-2 f-inv2 ax-eq-refl ax-mul-cong
  syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add f-inv2 f-inv2
  syn-add syn-1 syn-1 syn-add f-inv2 syn-mul syn-1 f-inv2 syn-mul syn-1
  f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-add syn-1 syn-1 f-inv2
  lem-distrib-r syn-1 f-inv2 syn-mul f-inv2 syn-1 f-inv2 syn-mul f-inv2
  f-inv2 lem-one-mul f-inv2 lem-one-mul ax-add-cong lem-eq-trans f-inv2
  f-inv2 syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-th ax-eq-refl
  ax-mul-cong f-inv2 f-inv2 syn-add f-th syn-mul f-inv2 f-th syn-mul
  f-inv2 f-th syn-mul syn-add f-inv2 f-th syn-mul f-inv2 f-th syn-mul
  syn-add f-inv2 f-inv2 syn-add f-th syn-mul f-inv2 f-th syn-mul f-inv2
  f-th syn-mul syn-add f-inv2 f-th syn-mul f-inv2 f-th syn-mul syn-add
  f-inv2 f-inv2 f-th lem-distrib-r f-inv2 f-th syn-mul f-inv2 f-th
  syn-mul f-inv2 f-th syn-mul f-inv2 f-th syn-mul f-inv2 f-th syn-mul
  ax-eq-refl f-inv2 f-th syn-mul ax-eq-refl ax-add-cong lem-eq-trans
  f-inv2 f-th syn-mul f-inv2 f-th syn-mul syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans lem-eq-trans $.

$( RoCAOS Theorem 1a (Rotary Encode->Decode Content Sum): over any commutative $)
$( ring with `2 * inv2 = 1`, `u = inv2*(c + th)` and `v = inv2*(c - th)` satisfy `u + v = c`. $)
${
  thm-rotary-enc-dec-c.1 $e |- ( ( 2 * inv2 ) = 1 ) $.
  thm-rotary-enc-dec-c $p |- ( ( rotU ( inv2 , c , th ) + rotV ( inv2 , c , th ) ) = c ) $=
    f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-add syn-1 f-c
    syn-mul f-c f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-add
    syn-2 f-inv2 syn-mul f-c syn-mul syn-1 f-c syn-mul f-c f-th f-inv2
    lem-rotary-sum-poly syn-2 f-inv2 syn-mul syn-1 f-c f-c
    thm-rotary-enc-dec-c.1 f-c ax-eq-refl ax-mul-cong lem-eq-trans f-c
    lem-one-mul lem-eq-trans $.
$}

$( RoCAOS Theorem 1b (Rotary Encode->Decode Phase Difference): over any commutative $)
$( ring with `2 * inv2 = 1`, `u = inv2*(c + th)` and `v = inv2*(c - th)` satisfy `u - v = th`. $)
${
  thm-rotary-enc-dec-theta.1 $e |- ( ( 2 * inv2 ) = 1 ) $.
  thm-rotary-enc-dec-theta $p |- ( ( rotU ( inv2 , c , th ) - rotV ( inv2 , c , th ) ) = th ) $=
    f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-sub syn-1 f-th
    syn-mul f-th f-c f-th f-inv2 syn-rotU f-c f-th f-inv2 syn-rotV syn-sub
    syn-2 f-inv2 syn-mul f-th syn-mul syn-1 f-th syn-mul f-c f-th f-inv2
    lem-rotary-diff-poly syn-2 f-inv2 syn-mul syn-1 f-th f-th
    thm-rotary-enc-dec-theta.1 f-th ax-eq-refl ax-mul-cong lem-eq-trans
    f-th lem-one-mul lem-eq-trans $.
$}

$( RoCAOS Theorem 1c (Rotary Decode->Encode Inverse Bijection): over any commutative $)
$( ring with `2 * inv2 = 1`, `rotEnc(inv2, u + v, u - v) =p < u , v >`.     $)
${
  thm-rotary-dec-enc.1   $e |- ( ( 2 * inv2 ) = 1 ) $.
  thm-rotary-dec-enc $p |- ( rotEnc ( inv2 , ( u + v ) , ( u - v ) ) =p < u , v > ) $=
    f-u f-v syn-add f-u f-v syn-sub f-inv2 syn-rotU f-u f-v syn-add f-u
    f-v syn-sub f-inv2 syn-rotV f-u f-v syn-add f-u f-v syn-sub f-inv2
    syn-rotEnc f-u f-v syn-pair f-u f-v syn-add f-u f-v syn-sub f-inv2
    df-rot-enc f-u f-v syn-add f-u f-v syn-sub f-inv2 syn-rotU f-u f-u f-v
    syn-add f-u f-v syn-sub f-inv2 syn-rotV f-v f-u f-v syn-add f-u f-v
    syn-sub f-inv2 syn-rotU syn-1 f-u syn-mul f-u f-u f-v syn-add f-u f-v
    syn-sub f-inv2 syn-rotU syn-2 f-inv2 syn-mul f-u syn-mul syn-1 f-u
    syn-mul f-u f-v syn-add f-u f-v syn-sub f-inv2 syn-rotU f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-add syn-mul syn-2 f-inv2 syn-mul f-u
    syn-mul f-u f-v syn-add f-u f-v syn-sub f-inv2 df-rot-u f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-add syn-mul f-inv2 f-u syn-mul f-inv2 f-u
    syn-mul syn-add syn-2 f-inv2 syn-mul f-u syn-mul f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-add syn-mul f-inv2 f-u f-u syn-add syn-mul
    f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add f-inv2 f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-add f-u f-u syn-add f-inv2 ax-eq-refl f-u
    f-v syn-add f-u f-v syn-sub syn-add f-u f-v syn-add f-u f-v syn-neg
    syn-add syn-add f-u f-u syn-add f-u f-v syn-add f-u f-v syn-add f-u
    f-v syn-sub f-u f-v syn-neg syn-add f-u f-v syn-add f-u f-v syn-add
    f-u f-v syn-add f-u f-u f-v f-v f-u ax-eq-refl f-v ax-eq-refl
    ax-add-cong f-u f-v syn-add ax-eq-refl lem-eq-trans f-u f-v syn-sub
    f-u f-v syn-neg syn-add f-u f-v syn-neg syn-add f-u f-v syn-sub f-u
    f-v syn-neg syn-add f-u f-v syn-neg syn-add f-u f-v df-sub f-u f-u f-v
    syn-neg f-v syn-neg f-u ax-eq-refl f-v syn-neg f-v syn-neg f-v syn-neg
    f-v f-v f-v ax-eq-refl ax-neg-cong f-v syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-u f-v syn-neg syn-add ax-eq-refl
    lem-eq-trans ax-add-cong f-u f-v syn-add f-u f-v syn-neg syn-add
    syn-add f-u f-u syn-add f-u f-u syn-add f-u f-v syn-add f-u f-v
    syn-neg syn-add syn-add f-u f-v f-u f-v syn-neg syn-add syn-add
    syn-add f-u f-u syn-add f-u f-v f-u f-v syn-neg syn-add ax-add-assoc
    f-u f-u f-v f-u f-v syn-neg syn-add syn-add f-u f-u ax-eq-refl f-v f-u
    f-v syn-neg syn-add syn-add f-u syn-0 syn-add f-u f-v f-u f-v syn-neg
    syn-add syn-add f-u f-v f-v syn-neg syn-add syn-add f-u syn-0 syn-add
    f-v f-u f-v syn-neg lem-add-left-comm f-u f-u f-v f-v syn-neg syn-add
    syn-0 f-u ax-eq-refl f-v ax-add-neg ax-add-cong lem-eq-trans f-u
    ax-add-zero lem-eq-trans ax-add-cong lem-eq-trans f-u f-u syn-add
    ax-eq-refl lem-eq-trans lem-eq-trans ax-mul-cong f-inv2 f-u f-u
    syn-add syn-mul f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add f-inv2
    f-u syn-mul f-inv2 f-u syn-mul syn-add f-inv2 f-u f-u syn-add syn-mul
    f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add f-inv2 f-u syn-mul
    f-inv2 f-u syn-mul syn-add f-inv2 f-u f-u ax-distrib f-inv2 f-u
    syn-mul f-inv2 f-u syn-mul f-inv2 f-u syn-mul f-inv2 f-u syn-mul
    f-inv2 f-u syn-mul ax-eq-refl f-inv2 f-u syn-mul ax-eq-refl
    ax-add-cong lem-eq-trans f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add
    ax-eq-refl lem-eq-trans lem-eq-trans syn-2 f-inv2 syn-mul f-u syn-mul
    f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add syn-2 f-inv2 syn-mul f-u
    syn-mul f-inv2 f-inv2 syn-add f-u syn-mul f-inv2 f-u syn-mul f-inv2
    f-u syn-mul syn-add syn-2 f-inv2 syn-mul f-inv2 f-inv2 syn-add f-u f-u
    syn-2 f-inv2 syn-mul syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2
    syn-add syn-2 syn-1 syn-1 syn-add f-inv2 f-inv2 df-2 f-inv2 ax-eq-refl
    ax-mul-cong syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add
    f-inv2 f-inv2 syn-add syn-1 syn-1 syn-add f-inv2 syn-mul syn-1 f-inv2
    syn-mul syn-1 f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-add syn-1 syn-1
    f-inv2 lem-distrib-r syn-1 f-inv2 syn-mul f-inv2 syn-1 f-inv2 syn-mul
    f-inv2 f-inv2 lem-one-mul f-inv2 lem-one-mul ax-add-cong lem-eq-trans
    f-inv2 f-inv2 syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-u
    ax-eq-refl ax-mul-cong f-inv2 f-inv2 syn-add f-u syn-mul f-inv2 f-u
    syn-mul f-inv2 f-u syn-mul syn-add f-inv2 f-u syn-mul f-inv2 f-u
    syn-mul syn-add f-inv2 f-inv2 syn-add f-u syn-mul f-inv2 f-u syn-mul
    f-inv2 f-u syn-mul syn-add f-inv2 f-u syn-mul f-inv2 f-u syn-mul
    syn-add f-inv2 f-inv2 f-u lem-distrib-r f-inv2 f-u syn-mul f-inv2 f-u
    syn-mul f-inv2 f-u syn-mul f-inv2 f-u syn-mul f-inv2 f-u syn-mul
    ax-eq-refl f-inv2 f-u syn-mul ax-eq-refl ax-add-cong lem-eq-trans
    f-inv2 f-u syn-mul f-inv2 f-u syn-mul syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans lem-eq-sym lem-eq-trans lem-eq-trans syn-2 f-inv2 syn-mul
    syn-1 f-u f-u thm-rotary-dec-enc.1 f-u ax-eq-refl ax-mul-cong
    lem-eq-trans f-u lem-one-mul lem-eq-trans f-u f-v syn-add f-u f-v
    syn-sub f-inv2 syn-rotV syn-1 f-v syn-mul f-v f-u f-v syn-add f-u f-v
    syn-sub f-inv2 syn-rotV syn-2 f-inv2 syn-mul f-v syn-mul syn-1 f-v
    syn-mul f-u f-v syn-add f-u f-v syn-sub f-inv2 syn-rotV f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-sub syn-mul syn-2 f-inv2 syn-mul f-v
    syn-mul f-u f-v syn-add f-u f-v syn-sub f-inv2 df-rot-v f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-sub syn-mul f-inv2 f-v syn-mul f-inv2 f-v
    syn-mul syn-add syn-2 f-inv2 syn-mul f-v syn-mul f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-sub syn-mul f-inv2 f-v f-v syn-add syn-mul
    f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add f-inv2 f-inv2 f-u f-v
    syn-add f-u f-v syn-sub syn-sub f-v f-v syn-add f-inv2 ax-eq-refl f-u
    f-v syn-add f-u f-v syn-sub syn-sub f-u f-v syn-add f-u syn-neg f-v
    syn-add syn-add f-v f-v syn-add f-u f-v syn-add f-u f-v syn-sub
    syn-sub f-u f-v syn-add f-u f-v syn-sub syn-neg syn-add f-u f-v
    syn-add f-u syn-neg f-v syn-add syn-add f-u f-v syn-add f-u f-v
    syn-sub df-sub f-u f-v syn-add f-u f-v syn-add f-u f-v syn-sub syn-neg
    f-u syn-neg f-v syn-add f-u f-v syn-add f-u f-v syn-add f-u f-v
    syn-add f-u f-u f-v f-v f-u ax-eq-refl f-v ax-eq-refl ax-add-cong f-u
    f-v syn-add ax-eq-refl lem-eq-trans f-u f-v syn-sub syn-neg f-u f-v
    syn-neg syn-add syn-neg f-u syn-neg f-v syn-add f-u f-v syn-sub f-u
    f-v syn-neg syn-add f-u f-v syn-sub f-u f-v syn-neg syn-add f-u f-v
    syn-neg syn-add f-u f-v syn-sub f-u f-v syn-neg syn-add f-u f-v
    syn-neg syn-add f-u f-v df-sub f-u f-u f-v syn-neg f-v syn-neg f-u
    ax-eq-refl f-v syn-neg f-v syn-neg f-v syn-neg f-v f-v f-v ax-eq-refl
    ax-neg-cong f-v syn-neg ax-eq-refl lem-eq-trans ax-add-cong
    lem-eq-trans f-u f-v syn-neg syn-add ax-eq-refl lem-eq-trans
    ax-neg-cong f-u f-v syn-neg syn-add syn-neg f-u syn-neg f-v syn-neg
    syn-neg syn-add f-u syn-neg f-v syn-add f-u f-v syn-neg
    lem-neg-distrib f-u syn-neg f-u syn-neg f-v syn-neg syn-neg f-v f-u
    syn-neg ax-eq-refl f-v lem-neg-neg ax-add-cong lem-eq-trans
    lem-eq-trans ax-add-cong lem-eq-trans f-u f-v syn-add f-u syn-neg f-v
    syn-add syn-add f-u f-u syn-neg f-v f-v syn-add syn-add syn-add f-v
    f-v syn-add f-u f-v syn-add f-u syn-neg f-v syn-add syn-add f-u f-v
    f-u syn-neg f-v syn-add syn-add syn-add f-u f-u syn-neg f-v f-v
    syn-add syn-add syn-add f-u f-v f-u syn-neg f-v syn-add ax-add-assoc
    f-u f-u f-v f-u syn-neg f-v syn-add syn-add f-u syn-neg f-v f-v
    syn-add syn-add f-u ax-eq-refl f-v f-u syn-neg f-v syn-add syn-add f-u
    syn-neg f-v f-v syn-add syn-add f-u syn-neg f-v f-v syn-add syn-add
    f-v f-u syn-neg f-v lem-add-left-comm f-u syn-neg f-u syn-neg f-v f-v
    syn-add f-v f-v syn-add f-u syn-neg ax-eq-refl f-v f-v syn-add
    ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans f-u f-v
    f-v syn-add lem-cancel-head-pn lem-eq-trans lem-eq-trans ax-mul-cong
    f-inv2 f-v f-v syn-add syn-mul f-inv2 f-v syn-mul f-inv2 f-v syn-mul
    syn-add f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add f-inv2 f-v f-v
    syn-add syn-mul f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add f-inv2
    f-v syn-mul f-inv2 f-v syn-mul syn-add f-inv2 f-v f-v ax-distrib
    f-inv2 f-v syn-mul f-inv2 f-v syn-mul f-inv2 f-v syn-mul f-inv2 f-v
    syn-mul f-inv2 f-v syn-mul ax-eq-refl f-inv2 f-v syn-mul ax-eq-refl
    ax-add-cong lem-eq-trans f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add
    ax-eq-refl lem-eq-trans lem-eq-trans syn-2 f-inv2 syn-mul f-v syn-mul
    f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add syn-2 f-inv2 syn-mul f-v
    syn-mul f-inv2 f-inv2 syn-add f-v syn-mul f-inv2 f-v syn-mul f-inv2
    f-v syn-mul syn-add syn-2 f-inv2 syn-mul f-inv2 f-inv2 syn-add f-v f-v
    syn-2 f-inv2 syn-mul syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2
    syn-add syn-2 syn-1 syn-1 syn-add f-inv2 f-inv2 df-2 f-inv2 ax-eq-refl
    ax-mul-cong syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add
    f-inv2 f-inv2 syn-add syn-1 syn-1 syn-add f-inv2 syn-mul syn-1 f-inv2
    syn-mul syn-1 f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-add syn-1 syn-1
    f-inv2 lem-distrib-r syn-1 f-inv2 syn-mul f-inv2 syn-1 f-inv2 syn-mul
    f-inv2 f-inv2 lem-one-mul f-inv2 lem-one-mul ax-add-cong lem-eq-trans
    f-inv2 f-inv2 syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-v
    ax-eq-refl ax-mul-cong f-inv2 f-inv2 syn-add f-v syn-mul f-inv2 f-v
    syn-mul f-inv2 f-v syn-mul syn-add f-inv2 f-v syn-mul f-inv2 f-v
    syn-mul syn-add f-inv2 f-inv2 syn-add f-v syn-mul f-inv2 f-v syn-mul
    f-inv2 f-v syn-mul syn-add f-inv2 f-v syn-mul f-inv2 f-v syn-mul
    syn-add f-inv2 f-inv2 f-v lem-distrib-r f-inv2 f-v syn-mul f-inv2 f-v
    syn-mul f-inv2 f-v syn-mul f-inv2 f-v syn-mul f-inv2 f-v syn-mul
    ax-eq-refl f-inv2 f-v syn-mul ax-eq-refl ax-add-cong lem-eq-trans
    f-inv2 f-v syn-mul f-inv2 f-v syn-mul syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans lem-eq-sym lem-eq-trans lem-eq-trans syn-2 f-inv2 syn-mul
    syn-1 f-v f-v thm-rotary-dec-enc.1 f-v ax-eq-refl ax-mul-cong
    lem-eq-trans f-v lem-one-mul lem-eq-trans ax-pair-cong ax-eqp-trans $.
$}

$( Doubling identity `2 * a = a + a`.                                       $)
lem-two-mul-double $p |- ( ( 2 * a ) = ( a + a ) ) $=
  syn-2 f-a syn-mul f-a f-a syn-add f-a f-a syn-add syn-2 f-a syn-mul
  syn-1 syn-1 syn-add f-a syn-mul f-a f-a syn-add syn-2 syn-1 syn-1
  syn-add f-a f-a df-2 f-a ax-eq-refl ax-mul-cong syn-1 syn-1 syn-add
  f-a syn-mul f-a f-a syn-add f-a f-a syn-add syn-1 syn-1 syn-add f-a
  syn-mul syn-1 f-a syn-mul syn-1 f-a syn-mul syn-add f-a f-a syn-add
  syn-1 syn-1 f-a lem-distrib-r syn-1 f-a syn-mul f-a syn-1 f-a syn-mul
  f-a f-a lem-one-mul f-a lem-one-mul ax-add-cong lem-eq-trans f-a f-a
  syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-a f-a syn-add f-a f-a
  syn-add f-a f-a syn-add f-a f-a syn-add f-a f-a syn-add f-a f-a f-a
  f-a f-a ax-eq-refl f-a ax-eq-refl ax-add-cong f-a f-a syn-add
  ax-eq-refl lem-eq-trans lem-eq-sym lem-eq-trans $.

$( Exact binary-limb ring proof that `2 * 42 = 83 + 1` with zero numerical axioms. $)
lem-ring-2-mul-42-eq-84 $p |- ( ( 2 * 42 ) = ( 83 + 1 ) ) $=
  syn-2 syn-42 syn-mul syn-64 syn-16 syn-2 syn-1 syn-add syn-add syn-add
  syn-1 syn-add syn-83 syn-1 syn-add syn-2 syn-42 syn-mul syn-64 syn-16
  syn-2 syn-1 syn-1 syn-add syn-add syn-add syn-add syn-64 syn-16 syn-2
  syn-1 syn-add syn-add syn-add syn-1 syn-add syn-2 syn-42 syn-mul
  syn-64 syn-16 syn-2 syn-2 syn-add syn-add syn-add syn-64 syn-16 syn-2
  syn-1 syn-1 syn-add syn-add syn-add syn-add syn-2 syn-42 syn-mul
  syn-64 syn-16 syn-4 syn-add syn-add syn-64 syn-16 syn-2 syn-2 syn-add
  syn-add syn-add syn-2 syn-42 syn-mul syn-64 syn-2 syn-8 syn-mul syn-2
  syn-2 syn-mul syn-add syn-add syn-64 syn-16 syn-4 syn-add syn-add
  syn-2 syn-42 syn-mul syn-2 syn-32 syn-mul syn-2 syn-8 syn-2 syn-add
  syn-mul syn-add syn-64 syn-2 syn-8 syn-mul syn-2 syn-2 syn-mul syn-add
  syn-add syn-2 syn-42 syn-mul syn-2 syn-32 syn-8 syn-2 syn-add syn-add
  syn-mul syn-2 syn-32 syn-mul syn-2 syn-8 syn-2 syn-add syn-mul syn-add
  syn-2 syn-2 syn-42 syn-32 syn-8 syn-2 syn-add syn-add syn-2 ax-eq-refl
  df-42 ax-mul-cong syn-2 syn-32 syn-8 syn-2 syn-add ax-distrib
  lem-eq-trans syn-2 syn-32 syn-mul syn-64 syn-2 syn-8 syn-2 syn-add
  syn-mul syn-2 syn-8 syn-mul syn-2 syn-2 syn-mul syn-add syn-2 syn-32
  syn-mul syn-32 syn-32 syn-add syn-64 syn-32 lem-two-mul-double syn-64
  syn-32 syn-32 syn-add df-64 lem-eq-sym lem-eq-trans syn-2 syn-8 syn-2
  ax-distrib ax-add-cong lem-eq-trans syn-64 syn-64 syn-2 syn-8 syn-mul
  syn-2 syn-2 syn-mul syn-add syn-16 syn-4 syn-add syn-64 ax-eq-refl
  syn-2 syn-8 syn-mul syn-16 syn-2 syn-2 syn-mul syn-4 syn-2 syn-8
  syn-mul syn-8 syn-8 syn-add syn-16 syn-8 lem-two-mul-double syn-16
  syn-8 syn-8 syn-add df-16 lem-eq-sym lem-eq-trans syn-2 syn-2 syn-mul
  syn-2 syn-2 syn-add syn-4 syn-2 lem-two-mul-double syn-4 syn-2 syn-2
  syn-add df-4 lem-eq-sym lem-eq-trans ax-add-cong ax-add-cong
  lem-eq-trans syn-64 syn-64 syn-16 syn-4 syn-add syn-16 syn-2 syn-2
  syn-add syn-add syn-64 ax-eq-refl syn-16 syn-16 syn-4 syn-2 syn-2
  syn-add syn-16 ax-eq-refl df-4 ax-add-cong ax-add-cong lem-eq-trans
  syn-64 syn-64 syn-16 syn-2 syn-2 syn-add syn-add syn-16 syn-2 syn-1
  syn-1 syn-add syn-add syn-add syn-64 ax-eq-refl syn-16 syn-16 syn-2
  syn-2 syn-add syn-2 syn-1 syn-1 syn-add syn-add syn-16 ax-eq-refl
  syn-2 syn-2 syn-2 syn-1 syn-1 syn-add syn-2 ax-eq-refl df-2
  ax-add-cong ax-add-cong ax-add-cong lem-eq-trans syn-64 syn-16 syn-2
  syn-1 syn-1 syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-1
  syn-16 syn-64 syn-add syn-add syn-add syn-add syn-add syn-64 syn-16
  syn-2 syn-1 syn-add syn-add syn-add syn-1 syn-add syn-64 syn-16 syn-2
  syn-1 syn-1 syn-add syn-add syn-add syn-add syn-64 syn-1 syn-1 syn-1
  syn-1 syn-16 syn-add syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1
  syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-add syn-add syn-64
  syn-64 syn-16 syn-2 syn-1 syn-1 syn-add syn-add syn-add syn-1 syn-1
  syn-1 syn-1 syn-16 syn-add syn-add syn-add syn-add syn-64 ax-eq-refl
  syn-16 syn-2 syn-1 syn-1 syn-add syn-add syn-add syn-16 syn-1 syn-1
  syn-1 syn-1 syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-1
  syn-16 syn-add syn-add syn-add syn-add syn-16 syn-16 syn-2 syn-1 syn-1
  syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-add syn-add syn-add syn-16
  ax-eq-refl syn-2 syn-1 syn-1 syn-add syn-add syn-1 syn-1 syn-add syn-1
  syn-1 syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-add syn-add syn-add
  syn-2 syn-1 syn-1 syn-add syn-1 syn-1 syn-add syn-1 syn-1 syn-add df-2
  syn-1 syn-1 syn-add syn-1 syn-1 syn-add syn-1 syn-1 syn-add syn-1
  syn-1 syn-1 syn-1 syn-1 ax-eq-refl syn-1 ax-eq-refl ax-add-cong syn-1
  syn-1 syn-add ax-eq-refl lem-eq-trans ax-add-cong syn-1 syn-1 syn-add
  syn-1 syn-1 syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-add syn-add
  syn-add syn-1 syn-1 syn-1 syn-1 syn-add syn-add syn-add syn-1 syn-1
  syn-add syn-1 syn-1 syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-add
  syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-add syn-add syn-add syn-1
  syn-1 syn-1 syn-1 syn-add ax-add-assoc syn-1 syn-1 syn-1 syn-1 syn-1
  syn-add syn-add syn-1 syn-1 syn-1 syn-add syn-add syn-1 ax-eq-refl
  syn-1 syn-1 syn-1 syn-add syn-add ax-eq-refl ax-add-cong lem-eq-trans
  syn-1 syn-1 syn-1 syn-1 syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans ax-add-cong syn-16 syn-1 syn-1 syn-1 syn-1
  syn-add syn-add syn-add syn-add syn-1 syn-16 syn-1 syn-1 syn-1 syn-add
  syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-16 syn-add syn-add
  syn-add syn-add syn-16 syn-1 syn-1 syn-1 syn-1 syn-add syn-add
  lem-add-left-comm syn-1 syn-1 syn-16 syn-1 syn-1 syn-1 syn-add syn-add
  syn-add syn-1 syn-1 syn-1 syn-16 syn-add syn-add syn-add syn-1
  ax-eq-refl syn-16 syn-1 syn-1 syn-1 syn-add syn-add syn-add syn-1
  syn-16 syn-1 syn-1 syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16
  syn-add syn-add syn-add syn-16 syn-1 syn-1 syn-1 syn-add
  lem-add-left-comm syn-1 syn-1 syn-16 syn-1 syn-1 syn-add syn-add syn-1
  syn-1 syn-16 syn-add syn-add syn-1 ax-eq-refl syn-16 syn-1 syn-1
  syn-add syn-add syn-1 syn-16 syn-1 syn-add syn-add syn-1 syn-1 syn-16
  syn-add syn-add syn-16 syn-1 syn-1 lem-add-left-comm syn-1 syn-1
  syn-16 syn-1 syn-add syn-1 syn-16 syn-add syn-1 ax-eq-refl syn-16
  syn-1 ax-add-comm ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong syn-64 syn-1 syn-1
  syn-1 syn-1 syn-16 syn-add syn-add syn-add syn-add syn-add syn-1
  syn-64 syn-1 syn-1 syn-1 syn-16 syn-add syn-add syn-add syn-add
  syn-add syn-1 syn-1 syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add
  syn-add syn-add syn-64 syn-1 syn-1 syn-1 syn-1 syn-16 syn-add syn-add
  syn-add lem-add-left-comm syn-1 syn-1 syn-64 syn-1 syn-1 syn-1 syn-16
  syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-add syn-1 ax-eq-refl syn-64 syn-1 syn-1
  syn-1 syn-16 syn-add syn-add syn-add syn-add syn-1 syn-64 syn-1 syn-1
  syn-16 syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-add syn-64 syn-1 syn-1 syn-1 syn-16
  syn-add syn-add lem-add-left-comm syn-1 syn-1 syn-64 syn-1 syn-1
  syn-16 syn-add syn-add syn-add syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-1 ax-eq-refl syn-64 syn-1 syn-1 syn-16 syn-add
  syn-add syn-add syn-1 syn-64 syn-1 syn-16 syn-add syn-add syn-add
  syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-64 syn-1 syn-1
  syn-16 syn-add lem-add-left-comm syn-1 syn-1 syn-64 syn-1 syn-16
  syn-add syn-add syn-1 syn-16 syn-64 syn-add syn-add syn-1 ax-eq-refl
  syn-64 syn-1 syn-16 syn-add syn-add syn-1 syn-64 syn-16 syn-add
  syn-add syn-1 syn-16 syn-64 syn-add syn-add syn-64 syn-1 syn-16
  lem-add-left-comm syn-1 syn-1 syn-64 syn-16 syn-add syn-16 syn-64
  syn-add syn-1 ax-eq-refl syn-64 syn-16 ax-add-comm ax-add-cong
  lem-eq-trans ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans lem-eq-trans syn-64 syn-16 syn-2 syn-1
  syn-add syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-add syn-add syn-64 syn-16 syn-2
  syn-1 syn-add syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1
  syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-add syn-add syn-64
  syn-16 syn-2 syn-1 syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-add syn-1 syn-1 syn-64 syn-16 syn-2
  syn-1 syn-add syn-add syn-add syn-64 syn-1 syn-1 syn-1 syn-16 syn-add
  syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-add syn-64 syn-64 syn-16 syn-2 syn-1 syn-add
  syn-add syn-1 syn-1 syn-1 syn-16 syn-add syn-add syn-add syn-64
  ax-eq-refl syn-16 syn-2 syn-1 syn-add syn-add syn-16 syn-1 syn-1 syn-1
  syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-add syn-add
  syn-add syn-16 syn-16 syn-2 syn-1 syn-add syn-1 syn-1 syn-1 syn-add
  syn-add syn-16 ax-eq-refl syn-2 syn-1 syn-add syn-1 syn-1 syn-add
  syn-1 syn-add syn-1 syn-1 syn-1 syn-add syn-add syn-2 syn-1 syn-1
  syn-add syn-1 syn-1 df-2 syn-1 ax-eq-refl ax-add-cong syn-1 syn-1
  syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-add syn-add syn-1 syn-1
  syn-1 syn-add syn-add syn-1 syn-1 syn-add syn-1 syn-add syn-1 syn-1
  syn-1 syn-add syn-add syn-1 syn-1 syn-1 syn-add syn-add syn-1 syn-1
  syn-1 ax-add-assoc syn-1 syn-1 syn-1 syn-1 syn-add syn-1 syn-1 syn-add
  syn-1 ax-eq-refl syn-1 syn-1 syn-add ax-eq-refl ax-add-cong
  lem-eq-trans syn-1 syn-1 syn-1 syn-add syn-add ax-eq-refl lem-eq-trans
  lem-eq-trans ax-add-cong syn-16 syn-1 syn-1 syn-1 syn-add syn-add
  syn-add syn-1 syn-16 syn-1 syn-1 syn-add syn-add syn-add syn-1 syn-1
  syn-1 syn-16 syn-add syn-add syn-add syn-16 syn-1 syn-1 syn-1 syn-add
  lem-add-left-comm syn-1 syn-1 syn-16 syn-1 syn-1 syn-add syn-add syn-1
  syn-1 syn-16 syn-add syn-add syn-1 ax-eq-refl syn-16 syn-1 syn-1
  syn-add syn-add syn-1 syn-16 syn-1 syn-add syn-add syn-1 syn-1 syn-16
  syn-add syn-add syn-16 syn-1 syn-1 lem-add-left-comm syn-1 syn-1
  syn-16 syn-1 syn-add syn-1 syn-16 syn-add syn-1 ax-eq-refl syn-16
  syn-1 ax-add-comm ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  lem-eq-trans ax-add-cong syn-64 syn-1 syn-1 syn-1 syn-16 syn-add
  syn-add syn-add syn-add syn-1 syn-64 syn-1 syn-1 syn-16 syn-add
  syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-add syn-64 syn-1 syn-1 syn-1 syn-16 syn-add
  syn-add lem-add-left-comm syn-1 syn-1 syn-64 syn-1 syn-1 syn-16
  syn-add syn-add syn-add syn-1 syn-1 syn-16 syn-64 syn-add syn-add
  syn-add syn-1 ax-eq-refl syn-64 syn-1 syn-1 syn-16 syn-add syn-add
  syn-add syn-1 syn-64 syn-1 syn-16 syn-add syn-add syn-add syn-1 syn-1
  syn-16 syn-64 syn-add syn-add syn-add syn-64 syn-1 syn-1 syn-16
  syn-add lem-add-left-comm syn-1 syn-1 syn-64 syn-1 syn-16 syn-add
  syn-add syn-1 syn-16 syn-64 syn-add syn-add syn-1 ax-eq-refl syn-64
  syn-1 syn-16 syn-add syn-add syn-1 syn-64 syn-16 syn-add syn-add syn-1
  syn-16 syn-64 syn-add syn-add syn-64 syn-1 syn-16 lem-add-left-comm
  syn-1 syn-1 syn-64 syn-16 syn-add syn-16 syn-64 syn-add syn-1
  ax-eq-refl syn-64 syn-16 ax-add-comm ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans lem-eq-trans syn-1
  ax-eq-refl ax-add-cong syn-1 syn-1 syn-1 syn-16 syn-64 syn-add syn-add
  syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1
  syn-16 syn-64 syn-add syn-add syn-add syn-add syn-1 syn-add syn-1
  syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-1 syn-add
  syn-add syn-1 syn-1 syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add
  syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64 syn-add syn-add
  syn-add syn-1 ax-add-assoc syn-1 syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-add syn-1 ax-eq-refl syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-1 syn-16
  syn-64 syn-add syn-add syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-add syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-1 syn-add syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-1 syn-add syn-add syn-1 syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-add syn-1 syn-1 syn-16 syn-64 syn-add syn-add
  syn-1 ax-add-assoc syn-1 syn-1 syn-1 syn-16 syn-64 syn-add syn-add
  syn-1 syn-add syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-1
  ax-eq-refl syn-1 syn-16 syn-64 syn-add syn-add syn-1 syn-add syn-1
  syn-1 syn-16 syn-64 syn-add syn-add syn-add syn-1 syn-1 syn-16 syn-64
  syn-add syn-add syn-add syn-1 syn-16 syn-64 syn-add syn-add syn-1
  syn-add syn-1 syn-16 syn-64 syn-add syn-1 syn-add syn-add syn-1 syn-1
  syn-16 syn-64 syn-add syn-add syn-add syn-1 syn-16 syn-64 syn-add
  syn-1 ax-add-assoc syn-1 syn-1 syn-16 syn-64 syn-add syn-1 syn-add
  syn-1 syn-16 syn-64 syn-add syn-add syn-1 ax-eq-refl syn-16 syn-64
  syn-add syn-1 syn-add syn-16 syn-1 syn-64 syn-add syn-add syn-1 syn-16
  syn-64 syn-add syn-add syn-16 syn-64 syn-add syn-1 syn-add syn-16
  syn-64 syn-1 syn-add syn-add syn-16 syn-1 syn-64 syn-add syn-add
  syn-16 syn-64 syn-1 ax-add-assoc syn-16 syn-16 syn-64 syn-1 syn-add
  syn-1 syn-64 syn-add syn-16 ax-eq-refl syn-64 syn-1 ax-add-comm
  ax-add-cong lem-eq-trans syn-16 syn-1 syn-64 syn-add syn-add syn-1
  syn-16 syn-64 syn-add syn-add syn-1 syn-16 syn-64 syn-add syn-add
  syn-16 syn-1 syn-64 lem-add-left-comm syn-1 syn-1 syn-16 syn-64
  syn-add syn-16 syn-64 syn-add syn-1 ax-eq-refl syn-16 syn-64 syn-add
  ax-eq-refl ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans syn-1 syn-1 syn-16 syn-64 syn-add syn-add syn-add
  ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans syn-1 syn-1 syn-1
  syn-16 syn-64 syn-add syn-add syn-add syn-add ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans syn-1 syn-1 syn-1 syn-1 syn-16 syn-64 syn-add
  syn-add syn-add syn-add syn-add ax-eq-refl lem-eq-trans lem-eq-trans
  lem-eq-sym lem-eq-trans lem-eq-trans syn-64 syn-16 syn-2 syn-1 syn-add
  syn-add syn-add syn-83 syn-1 syn-1 syn-83 syn-64 syn-16 syn-2 syn-1
  syn-add syn-add syn-add df-83 lem-eq-sym syn-1 ax-eq-refl ax-add-cong
  lem-eq-trans $.

$( Concrete F_83 unit certificate: under `83 = 0`, `2 * 42 = 1`.            $)
${
  thm-f83-two-mul-42.1   $e |- ( 83 = 0 ) $.
  thm-f83-two-mul-42 $p |- ( ( 2 * 42 ) = 1 ) $=
    syn-2 syn-42 syn-mul syn-0 syn-1 syn-add syn-1 syn-2 syn-42 syn-mul
    syn-83 syn-1 syn-add syn-0 syn-1 syn-add lem-ring-2-mul-42-eq-84
    syn-83 syn-0 syn-1 syn-1 thm-f83-two-mul-42.1 syn-1 ax-eq-refl
    ax-add-cong lem-eq-trans syn-1 lem-zero-add lem-eq-trans $.
$}

$( Instantiated F_83 (`83 = 0`, `inv2 = 42`) rotary sum reconstruction `u + v = c`. $)
${
  thm-f83-rotary-enc-dec-c.1 $e |- ( 83 = 0 ) $.
  thm-f83-rotary-enc-dec-c $p |- ( ( rotU ( 42 , c , th ) + rotV ( 42 , c , th ) ) = c ) $=
    f-c f-th syn-42 thm-f83-rotary-enc-dec-c.1 thm-f83-two-mul-42
    thm-rotary-enc-dec-c $.
$}

$( Instantiated F_83 (`83 = 0`, `inv2 = 42`) rotary phase reconstruction `u - v = th`. $)
${
  thm-f83-rotary-enc-dec-theta.1 $e |- ( 83 = 0 ) $.
  thm-f83-rotary-enc-dec-theta $p |- ( ( rotU ( 42 , c , th ) - rotV ( 42 , c , th ) ) = th ) $=
    f-c f-th syn-42 thm-f83-rotary-enc-dec-theta.1 thm-f83-two-mul-42
    thm-rotary-enc-dec-theta $.
$}

$( --- 6. Family 2: Counter-Rotation Invariance, Covariance & Odd Ring Steps --- $)
$( RoCAOS Theorem 2a (Counter-Rotation Content Invariance): under Rot_d(u, v) = (u+d, v-d), $)
$( the content sum `(u + d) + (v - d) = u + v` is strictly invariant.       $)
thm-counter-rot-c-invariant $p |- ( ( ( u + d ) + ( v - d ) ) = ( u + v ) ) $=
  f-u f-d syn-add f-v f-d syn-sub syn-add f-u f-v syn-add f-u f-v
  syn-add f-u f-d syn-add f-v f-d syn-sub syn-add f-d f-u syn-add f-d
  syn-neg f-v syn-add syn-add f-u f-v syn-add f-u f-d syn-add f-d f-u
  syn-add f-v f-d syn-sub f-d syn-neg f-v syn-add f-u f-d syn-add f-u
  f-d syn-add f-d f-u syn-add f-u f-u f-d f-d f-u ax-eq-refl f-d
  ax-eq-refl ax-add-cong f-u f-d ax-add-comm lem-eq-trans f-v f-d
  syn-sub f-v f-d syn-neg syn-add f-d syn-neg f-v syn-add f-v f-d
  syn-sub f-v f-d syn-neg syn-add f-v f-d syn-neg syn-add f-v f-d df-sub
  f-v f-v f-d syn-neg f-d syn-neg f-v ax-eq-refl f-d syn-neg f-d syn-neg
  f-d syn-neg f-d f-d f-d ax-eq-refl ax-neg-cong f-d syn-neg ax-eq-refl
  lem-eq-trans ax-add-cong lem-eq-trans f-v f-d syn-neg ax-add-comm
  lem-eq-trans ax-add-cong f-d f-u syn-add f-d syn-neg f-v syn-add
  syn-add f-d f-d syn-neg f-u f-v syn-add syn-add syn-add f-u f-v
  syn-add f-d f-u syn-add f-d syn-neg f-v syn-add syn-add f-d f-u f-d
  syn-neg f-v syn-add syn-add syn-add f-d f-d syn-neg f-u f-v syn-add
  syn-add syn-add f-d f-u f-d syn-neg f-v syn-add ax-add-assoc f-d f-d
  f-u f-d syn-neg f-v syn-add syn-add f-d syn-neg f-u f-v syn-add
  syn-add f-d ax-eq-refl f-u f-d syn-neg f-v syn-add syn-add f-d syn-neg
  f-u f-v syn-add syn-add f-d syn-neg f-u f-v syn-add syn-add f-u f-d
  syn-neg f-v lem-add-left-comm f-d syn-neg f-d syn-neg f-u f-v syn-add
  f-u f-v syn-add f-d syn-neg ax-eq-refl f-u f-v syn-add ax-eq-refl
  ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans f-d f-u f-v syn-add
  lem-cancel-head-pn lem-eq-trans lem-eq-trans f-u f-v syn-add f-u f-v
  syn-add f-u f-v syn-add f-u f-v syn-add f-u f-v syn-add f-u f-u f-v
  f-v f-u ax-eq-refl f-v ax-eq-refl ax-add-cong f-u f-v syn-add
  ax-eq-refl lem-eq-trans lem-eq-sym lem-eq-trans $.

$( RoCAOS Theorem 2b (Counter-Rotation Phase Covariance): under Rot_d(u, v) = (u+d, v-d), $)
$( the rotary phase transforms covariantly as `(u + d) - (v - d) = (u - v) + 2*d`. $)
thm-counter-rot-theta-covariant $p |- ( ( ( u + d ) - ( v - d ) ) = ( ( u - v ) + ( 2 * d ) ) ) $=
  f-u f-d syn-add f-v f-d syn-sub syn-sub f-d f-d f-u f-v syn-neg
  syn-add syn-add syn-add f-u f-v syn-sub syn-2 f-d syn-mul syn-add f-u
  f-d syn-add f-v f-d syn-sub syn-sub f-d f-u syn-add f-d f-v syn-neg
  syn-add syn-add f-d f-d f-u f-v syn-neg syn-add syn-add syn-add f-u
  f-d syn-add f-v f-d syn-sub syn-sub f-u f-d syn-add f-v f-d syn-sub
  syn-neg syn-add f-d f-u syn-add f-d f-v syn-neg syn-add syn-add f-u
  f-d syn-add f-v f-d syn-sub df-sub f-u f-d syn-add f-d f-u syn-add f-v
  f-d syn-sub syn-neg f-d f-v syn-neg syn-add f-u f-d syn-add f-u f-d
  syn-add f-d f-u syn-add f-u f-u f-d f-d f-u ax-eq-refl f-d ax-eq-refl
  ax-add-cong f-u f-d ax-add-comm lem-eq-trans f-v f-d syn-sub syn-neg
  f-d syn-neg f-v syn-add syn-neg f-d f-v syn-neg syn-add f-v f-d
  syn-sub f-d syn-neg f-v syn-add f-v f-d syn-sub f-v f-d syn-neg
  syn-add f-d syn-neg f-v syn-add f-v f-d syn-sub f-v f-d syn-neg
  syn-add f-v f-d syn-neg syn-add f-v f-d df-sub f-v f-v f-d syn-neg f-d
  syn-neg f-v ax-eq-refl f-d syn-neg f-d syn-neg f-d syn-neg f-d f-d f-d
  ax-eq-refl ax-neg-cong f-d syn-neg ax-eq-refl lem-eq-trans ax-add-cong
  lem-eq-trans f-v f-d syn-neg ax-add-comm lem-eq-trans ax-neg-cong f-d
  syn-neg f-v syn-add syn-neg f-d syn-neg syn-neg f-v syn-neg syn-add
  f-d f-v syn-neg syn-add f-d syn-neg f-v lem-neg-distrib f-d syn-neg
  syn-neg f-d f-v syn-neg f-v syn-neg f-d lem-neg-neg f-v syn-neg
  ax-eq-refl ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans f-d f-u syn-add f-d f-v syn-neg syn-add syn-add f-d f-d
  f-u f-v syn-neg syn-add syn-add syn-add f-d f-d f-u f-v syn-neg
  syn-add syn-add syn-add f-d f-u syn-add f-d f-v syn-neg syn-add
  syn-add f-d f-u f-d f-v syn-neg syn-add syn-add syn-add f-d f-d f-u
  f-v syn-neg syn-add syn-add syn-add f-d f-u f-d f-v syn-neg syn-add
  ax-add-assoc f-d f-d f-u f-d f-v syn-neg syn-add syn-add f-d f-u f-v
  syn-neg syn-add syn-add f-d ax-eq-refl f-u f-d f-v syn-neg syn-add
  syn-add f-d f-u f-v syn-neg syn-add syn-add f-d f-u f-v syn-neg
  syn-add syn-add f-u f-d f-v syn-neg lem-add-left-comm f-d f-d f-u f-v
  syn-neg syn-add f-u f-v syn-neg syn-add f-d ax-eq-refl f-u f-v syn-neg
  syn-add ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  f-d f-d f-u f-v syn-neg syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans f-u f-v syn-sub syn-2 f-d syn-mul syn-add
  f-d f-d f-u f-v syn-neg syn-add syn-add syn-add f-u f-v syn-sub syn-2
  f-d syn-mul syn-add f-u f-v syn-neg syn-add f-d f-d syn-add syn-add
  f-d f-d f-u f-v syn-neg syn-add syn-add syn-add f-u f-v syn-sub f-u
  f-v syn-neg syn-add syn-2 f-d syn-mul f-d f-d syn-add f-u f-v syn-sub
  f-u f-v syn-neg syn-add f-u f-v syn-neg syn-add f-u f-v syn-sub f-u
  f-v syn-neg syn-add f-u f-v syn-neg syn-add f-u f-v df-sub f-u f-u f-v
  syn-neg f-v syn-neg f-u ax-eq-refl f-v syn-neg f-v syn-neg f-v syn-neg
  f-v f-v f-v ax-eq-refl ax-neg-cong f-v syn-neg ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans f-u f-v syn-neg syn-add ax-eq-refl
  lem-eq-trans syn-2 f-d syn-mul syn-1 syn-1 syn-add f-d syn-mul f-d f-d
  syn-add syn-2 syn-1 syn-1 syn-add f-d f-d df-2 f-d ax-eq-refl
  ax-mul-cong syn-1 syn-1 syn-add f-d syn-mul f-d f-d syn-add f-d f-d
  syn-add syn-1 syn-1 syn-add f-d syn-mul syn-1 f-d syn-mul syn-1 f-d
  syn-mul syn-add f-d f-d syn-add syn-1 syn-1 f-d lem-distrib-r syn-1
  f-d syn-mul f-d syn-1 f-d syn-mul f-d f-d lem-one-mul f-d lem-one-mul
  ax-add-cong lem-eq-trans f-d f-d syn-add ax-eq-refl lem-eq-trans
  lem-eq-trans ax-add-cong f-u f-v syn-neg syn-add f-d f-d syn-add
  syn-add f-u f-d f-d f-v syn-neg syn-add syn-add syn-add f-d f-d f-u
  f-v syn-neg syn-add syn-add syn-add f-u f-v syn-neg syn-add f-d f-d
  syn-add syn-add f-u f-v syn-neg f-d f-d syn-add syn-add syn-add f-u
  f-d f-d f-v syn-neg syn-add syn-add syn-add f-u f-v syn-neg f-d f-d
  syn-add ax-add-assoc f-u f-u f-v syn-neg f-d f-d syn-add syn-add f-d
  f-d f-v syn-neg syn-add syn-add f-u ax-eq-refl f-v syn-neg f-d f-d
  syn-add syn-add f-d f-v syn-neg f-d syn-add syn-add f-d f-d f-v
  syn-neg syn-add syn-add f-v syn-neg f-d f-d lem-add-left-comm f-d f-d
  f-v syn-neg f-d syn-add f-d f-v syn-neg syn-add f-d ax-eq-refl f-v
  syn-neg f-d ax-add-comm ax-add-cong lem-eq-trans ax-add-cong
  lem-eq-trans f-u f-d f-d f-v syn-neg syn-add syn-add syn-add f-d f-u
  f-d f-v syn-neg syn-add syn-add syn-add f-d f-d f-u f-v syn-neg
  syn-add syn-add syn-add f-u f-d f-d f-v syn-neg syn-add
  lem-add-left-comm f-d f-d f-u f-d f-v syn-neg syn-add syn-add f-d f-u
  f-v syn-neg syn-add syn-add f-d ax-eq-refl f-u f-d f-v syn-neg syn-add
  syn-add f-d f-u f-v syn-neg syn-add syn-add f-d f-u f-v syn-neg
  syn-add syn-add f-u f-d f-v syn-neg lem-add-left-comm f-d f-d f-u f-v
  syn-neg syn-add f-u f-v syn-neg syn-add f-d ax-eq-refl f-u f-v syn-neg
  syn-add ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans $.

$( RoCAOS Theorem 2c (Exact Phase Dial Shift): setting `d = inv2 * s` under `2 * inv2 = 1` $)
$( rotates phase by exact `+ s` (`(u + inv2*s) - (v - inv2*s) = (u - v) + s`). $)
${
  thm-counter-rot-exact-shift.1 $e |- ( ( 2 * inv2 ) = 1 ) $.
  thm-counter-rot-exact-shift $p |- ( ( ( u + ( inv2 * s ) ) - ( v - ( inv2 * s ) ) ) = ( ( u - v ) + s ) ) $=
    f-u f-inv2 f-s syn-mul syn-add f-v f-inv2 f-s syn-mul syn-sub syn-sub
    f-u f-v syn-sub syn-2 f-inv2 f-s syn-mul syn-mul syn-add f-u f-v
    syn-sub f-s syn-add f-inv2 f-s syn-mul f-u f-v
    thm-counter-rot-theta-covariant f-u f-v syn-sub f-u f-v syn-sub syn-2
    f-inv2 f-s syn-mul syn-mul f-s f-u f-v syn-sub ax-eq-refl syn-2 f-inv2
    f-s syn-mul syn-mul syn-1 f-s syn-mul f-s syn-2 f-inv2 f-s syn-mul
    syn-mul syn-2 f-inv2 syn-mul f-s syn-mul syn-1 f-s syn-mul syn-2
    f-inv2 syn-mul f-s syn-mul syn-2 f-inv2 f-s syn-mul syn-mul syn-2
    f-inv2 f-s ax-mul-assoc lem-eq-sym syn-2 f-inv2 syn-mul syn-1 f-s f-s
    thm-counter-rot-exact-shift.1 f-s ax-eq-refl ax-mul-cong lem-eq-trans
    f-s lem-one-mul lem-eq-trans ax-add-cong lem-eq-trans $.
$}

$( Odd de Bruijn `(2*a + b)` Owner Persistence: whenever `2 * inv2 = 1` (`gcd(2, P) = 1`), $)
$( `inv2 * ((2*a + b) - b) = a` recovers predecessor `a` losslessly without shift erasure. $)
${
  thm-odd-debruijn-step-invertible.1 $e |- ( ( 2 * inv2 ) = 1 ) $.
  thm-odd-debruijn-step-invertible $p |- ( ( inv2 * ( ( ( 2 * a ) + b ) - b ) ) = a ) $=
    f-inv2 syn-2 f-a syn-mul f-b syn-add f-b syn-sub syn-mul syn-1 f-a
    syn-mul f-a f-inv2 syn-2 f-a syn-mul f-b syn-add f-b syn-sub syn-mul
    syn-2 f-inv2 syn-mul f-a syn-mul syn-1 f-a syn-mul f-inv2 syn-2 f-a
    syn-mul f-b syn-add f-b syn-sub syn-mul f-a f-inv2 syn-mul f-a f-inv2
    syn-mul syn-add syn-2 f-inv2 syn-mul f-a syn-mul f-inv2 syn-2 f-a
    syn-mul f-b syn-add f-b syn-sub syn-mul f-inv2 f-a f-a syn-add syn-mul
    f-a f-inv2 syn-mul f-a f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-2 f-a
    syn-mul f-b syn-add f-b syn-sub f-a f-a syn-add f-inv2 ax-eq-refl
    syn-2 f-a syn-mul f-b syn-add f-b syn-sub f-a f-a f-b syn-add syn-add
    f-b syn-neg syn-add f-a f-a syn-add syn-2 f-a syn-mul f-b syn-add f-b
    syn-sub syn-2 f-a syn-mul f-b syn-add f-b syn-neg syn-add f-a f-a f-b
    syn-add syn-add f-b syn-neg syn-add syn-2 f-a syn-mul f-b syn-add f-b
    df-sub syn-2 f-a syn-mul f-b syn-add f-a f-a f-b syn-add syn-add f-b
    syn-neg f-b syn-neg syn-2 f-a syn-mul f-b syn-add f-a f-a syn-add f-b
    syn-add f-a f-a f-b syn-add syn-add syn-2 f-a syn-mul f-a f-a syn-add
    f-b f-b syn-2 f-a syn-mul syn-1 syn-1 syn-add f-a syn-mul f-a f-a
    syn-add syn-2 syn-1 syn-1 syn-add f-a f-a df-2 f-a ax-eq-refl
    ax-mul-cong syn-1 syn-1 syn-add f-a syn-mul f-a f-a syn-add f-a f-a
    syn-add syn-1 syn-1 syn-add f-a syn-mul syn-1 f-a syn-mul syn-1 f-a
    syn-mul syn-add f-a f-a syn-add syn-1 syn-1 f-a lem-distrib-r syn-1
    f-a syn-mul f-a syn-1 f-a syn-mul f-a f-a lem-one-mul f-a lem-one-mul
    ax-add-cong lem-eq-trans f-a f-a syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans f-b ax-eq-refl ax-add-cong f-a f-a syn-add f-b syn-add
    f-a f-a f-b syn-add syn-add f-a f-a f-b syn-add syn-add f-a f-a
    syn-add f-b syn-add f-a f-a f-b syn-add syn-add f-a f-a f-b syn-add
    syn-add f-a f-a f-b ax-add-assoc f-a f-a f-a f-b syn-add f-a f-b
    syn-add f-a ax-eq-refl f-a f-b syn-add ax-eq-refl ax-add-cong
    lem-eq-trans f-a f-a f-b syn-add syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans f-b syn-neg f-b syn-neg f-b syn-neg f-b f-b f-b
    ax-eq-refl ax-neg-cong f-b syn-neg ax-eq-refl lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-a f-b syn-add syn-add f-b syn-neg syn-add f-a f-a
    syn-add f-a f-a syn-add f-a f-a f-b syn-add syn-add f-b syn-neg
    syn-add f-a f-a f-b syn-add f-b syn-neg syn-add syn-add f-a f-a
    syn-add f-a f-a f-b syn-add f-b syn-neg ax-add-assoc f-a f-a f-a f-b
    syn-add f-b syn-neg syn-add f-a f-a ax-eq-refl f-a f-b syn-add f-b
    syn-neg syn-add f-a syn-0 syn-add f-a f-a f-b syn-add f-b syn-neg
    syn-add f-a f-b f-b syn-neg syn-add syn-add f-a syn-0 syn-add f-a f-b
    f-b syn-neg ax-add-assoc f-a f-a f-b f-b syn-neg syn-add syn-0 f-a
    ax-eq-refl f-b ax-add-neg ax-add-cong lem-eq-trans f-a ax-add-zero
    lem-eq-trans ax-add-cong lem-eq-trans f-a f-a syn-add ax-eq-refl
    lem-eq-trans lem-eq-trans ax-mul-cong f-inv2 f-a f-a syn-add syn-mul
    f-a f-inv2 syn-mul f-a f-inv2 syn-mul syn-add f-a f-inv2 syn-mul f-a
    f-inv2 syn-mul syn-add f-inv2 f-a f-a syn-add syn-mul f-inv2 f-a
    syn-mul f-inv2 f-a syn-mul syn-add f-a f-inv2 syn-mul f-a f-inv2
    syn-mul syn-add f-inv2 f-a f-a ax-distrib f-inv2 f-a syn-mul f-a
    f-inv2 syn-mul f-inv2 f-a syn-mul f-a f-inv2 syn-mul f-inv2 f-a
    ax-mul-comm f-inv2 f-a ax-mul-comm ax-add-cong lem-eq-trans f-a f-inv2
    syn-mul f-a f-inv2 syn-mul syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans syn-2 f-inv2 syn-mul f-a syn-mul f-a f-inv2 syn-mul f-a
    f-inv2 syn-mul syn-add syn-2 f-inv2 syn-mul f-a syn-mul f-inv2 f-inv2
    syn-add f-a syn-mul f-a f-inv2 syn-mul f-a f-inv2 syn-mul syn-add
    syn-2 f-inv2 syn-mul f-inv2 f-inv2 syn-add f-a f-a syn-2 f-inv2
    syn-mul syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add syn-2
    syn-1 syn-1 syn-add f-inv2 f-inv2 df-2 f-inv2 ax-eq-refl ax-mul-cong
    syn-1 syn-1 syn-add f-inv2 syn-mul f-inv2 f-inv2 syn-add f-inv2 f-inv2
    syn-add syn-1 syn-1 syn-add f-inv2 syn-mul syn-1 f-inv2 syn-mul syn-1
    f-inv2 syn-mul syn-add f-inv2 f-inv2 syn-add syn-1 syn-1 f-inv2
    lem-distrib-r syn-1 f-inv2 syn-mul f-inv2 syn-1 f-inv2 syn-mul f-inv2
    f-inv2 lem-one-mul f-inv2 lem-one-mul ax-add-cong lem-eq-trans f-inv2
    f-inv2 syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-a ax-eq-refl
    ax-mul-cong f-inv2 f-inv2 syn-add f-a syn-mul f-a f-inv2 syn-mul f-a
    f-inv2 syn-mul syn-add f-a f-inv2 syn-mul f-a f-inv2 syn-mul syn-add
    f-inv2 f-inv2 syn-add f-a syn-mul f-inv2 f-a syn-mul f-inv2 f-a
    syn-mul syn-add f-a f-inv2 syn-mul f-a f-inv2 syn-mul syn-add f-inv2
    f-inv2 f-a lem-distrib-r f-inv2 f-a syn-mul f-a f-inv2 syn-mul f-inv2
    f-a syn-mul f-a f-inv2 syn-mul f-inv2 f-a ax-mul-comm f-inv2 f-a
    ax-mul-comm ax-add-cong lem-eq-trans f-a f-inv2 syn-mul f-a f-inv2
    syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans lem-eq-sym
    lem-eq-trans syn-2 f-inv2 syn-mul syn-1 f-a f-a
    thm-odd-debruijn-step-invertible.1 f-a ax-eq-refl ax-mul-cong
    lem-eq-trans f-a lem-one-mul lem-eq-trans $.
$}

$( --- 7. Family 3: Unrotatable c-Prefix Mode Non-Impersonation ---         $)
$( Because `prefixTag(f, u, v) = f(u + v)` factors through `c = u + v`, it is rotation-invariant. $)
thm-cprefix-rot-invariant $p |- ( prefixTag ( f , ( u + d ) , ( v - d ) ) = prefixTag ( f , u , v ) ) $=
  f-u f-d syn-add f-v f-d syn-sub f-f syn-prefixTag f-u f-v syn-add f-f
  syn-app f-u f-v f-f syn-prefixTag f-u f-d syn-add f-v f-d syn-sub f-f
  syn-prefixTag f-u f-d syn-add f-v f-d syn-sub syn-add f-f syn-app f-u
  f-v syn-add f-f syn-app f-u f-d syn-add f-v f-d syn-sub f-f
  df-prefix-tag f-u f-d syn-add f-v f-d syn-sub syn-add f-u f-v syn-add
  f-f f-d f-u f-v thm-counter-rot-c-invariant ax-app-cong lem-eq-trans
  f-u f-v f-f syn-prefixTag f-u f-v syn-add f-f syn-app f-u f-v f-f
  df-prefix-tag lem-eq-sym lem-eq-trans $.

$( RoCAOS Theorem 3 (Unrotatable c-Prefix Cross-Mode Non-Impersonation): a cell in $)
$( mode family A (`prefixTag(f, u, v) = tagA`) can never reach a distinct mode family B $)
$( (`~(tagA = tagB)`) under any counter-rotation `Rot_d(u, v) = (u + d, v - d)`. $)
${
  thm-cprefix-cross-mode-disjoint.1 $e |- ( prefixTag ( f , u , v ) = tagA ) $.
  thm-cprefix-cross-mode-disjoint.2 $e |- ~ ( tagA = tagB ) $.
  thm-cprefix-cross-mode-disjoint $p |- ~ ( prefixTag ( f , ( u + d ) , ( v - d ) ) = tagB ) $=
    f-u f-d syn-add f-v f-d syn-sub f-f syn-prefixTag f-tagB syn-weq
    f-tagA f-tagB syn-weq thm-cprefix-cross-mode-disjoint.2 f-tagA f-u f-d
    syn-add f-v f-d syn-sub f-f syn-prefixTag syn-weq f-u f-d syn-add f-v
    f-d syn-sub f-f syn-prefixTag f-tagB syn-weq f-tagA f-tagB syn-weq
    syn-wi f-u f-d syn-add f-v f-d syn-sub f-f syn-prefixTag f-tagA f-u
    f-d syn-add f-v f-d syn-sub f-f syn-prefixTag f-u f-v f-f
    syn-prefixTag f-tagA f-d f-u f-v f-f thm-cprefix-rot-invariant
    thm-cprefix-cross-mode-disjoint.1 lem-eq-trans lem-eq-sym f-tagA f-u
    f-d syn-add f-v f-d syn-sub f-f syn-prefixTag f-tagB ax-eq-trans-imp
    ax-mp lem-mt $.
$}

$( Inductive closure: chained counter-rotations `Rot_s(Rot_d(u, v))` remain disjoint from `tagB`. $)
${
  thm-cprefix-chain-disjoint.1 $e |- ( prefixTag ( f , u , v ) = tagA ) $.
  thm-cprefix-chain-disjoint.2 $e |- ~ ( tagA = tagB ) $.
  thm-cprefix-chain-disjoint $p |- ~ ( prefixTag ( f , ( ( u + d ) + s ) , ( ( v - d ) - s ) ) = tagB ) $=
    f-s f-u f-d syn-add f-v f-d syn-sub f-tagA f-tagB f-f f-u f-d syn-add
    f-v f-d syn-sub f-f syn-prefixTag f-u f-v f-f syn-prefixTag f-tagA f-d
    f-u f-v f-f thm-cprefix-rot-invariant thm-cprefix-chain-disjoint.1
    lem-eq-trans thm-cprefix-chain-disjoint.2
    thm-cprefix-cross-mode-disjoint $.
$}

$( --- 8. Family 4: Circular F_83[i] Unit-Norm Preservation ---             $)
$( Complex multiplication `(u + i*v)*(a + i*b) = (u*a - v*b) + i*(u*b + v*a)` over `i*i = -1`. $)
${
  thm-f83i-mul-re-im.1   $e |- ( ( i * i ) = ( - 1 ) ) $.
  thm-f83i-mul-re-im $p |- ( ( ( u + ( i * v ) ) * ( a + ( i * b ) ) ) = ( ( ( u * a ) - ( v * b ) ) + ( i * ( ( u * b ) + ( v * a ) ) ) ) ) $=
    f-u f-i f-v syn-mul syn-add f-a f-i f-b syn-mul syn-add syn-mul f-u
    f-a syn-mul syn-1 syn-neg f-v f-b syn-mul syn-mul syn-add f-i f-u f-b
    syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-u f-a syn-mul f-v
    f-b syn-mul syn-sub f-i f-u f-b syn-mul f-v f-a syn-mul syn-add
    syn-mul syn-add f-u f-i f-v syn-mul syn-add f-a f-i f-b syn-mul
    syn-add syn-mul f-u f-a syn-mul f-i f-i syn-mul f-v f-b syn-mul
    syn-mul syn-add f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul
    syn-add f-u f-a syn-mul syn-1 syn-neg f-v f-b syn-mul syn-mul syn-add
    f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-u f-i
    f-v syn-mul syn-add f-a f-i f-b syn-mul syn-add syn-mul f-a f-i f-v
    syn-mul syn-mul f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add syn-add f-u f-a
    syn-mul f-i f-i syn-mul f-v f-b syn-mul syn-mul syn-add f-i f-u f-b
    syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-u f-i f-v syn-mul
    syn-add f-a f-i f-b syn-mul syn-add syn-mul f-i f-v syn-mul f-u
    syn-add f-a f-b f-i syn-mul syn-add syn-mul f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add syn-add syn-add f-u f-i f-v syn-mul
    syn-add f-i f-v syn-mul f-u syn-add f-a f-i f-b syn-mul syn-add f-a
    f-b f-i syn-mul syn-add f-u f-i f-v syn-mul syn-add f-u f-i f-v
    syn-mul syn-add f-i f-v syn-mul f-u syn-add f-u f-u f-i f-v syn-mul
    f-i f-v syn-mul f-u ax-eq-refl f-i f-v syn-mul f-i f-v syn-mul f-i f-v
    syn-mul f-i f-i f-v f-v f-i ax-eq-refl f-v ax-eq-refl ax-mul-cong f-i
    f-v syn-mul ax-eq-refl lem-eq-trans ax-add-cong f-u f-i f-v syn-mul
    ax-add-comm lem-eq-trans f-a f-i f-b syn-mul syn-add f-a f-b f-i
    syn-mul syn-add f-a f-b f-i syn-mul syn-add f-a f-a f-i f-b syn-mul
    f-b f-i syn-mul f-a ax-eq-refl f-i f-b syn-mul f-i f-b syn-mul f-b f-i
    syn-mul f-i f-i f-b f-b f-i ax-eq-refl f-b ax-eq-refl ax-mul-cong f-i
    f-b ax-mul-comm lem-eq-trans ax-add-cong f-a f-b f-i syn-mul syn-add
    ax-eq-refl lem-eq-trans ax-mul-cong f-i f-v syn-mul f-u syn-add f-a
    f-b f-i syn-mul syn-add syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u
    syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add syn-add f-i f-v syn-mul f-u syn-add f-a f-b
    f-i syn-mul syn-add syn-mul f-i f-v syn-mul f-a f-b f-i syn-mul
    syn-add syn-mul f-u f-a f-b f-i syn-mul syn-add syn-mul syn-add f-a
    f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul
    syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    f-i f-v syn-mul f-u f-a f-b f-i syn-mul syn-add lem-distrib-r f-i f-v
    syn-mul f-a f-b f-i syn-mul syn-add syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul syn-add f-u f-a f-b
    f-i syn-mul syn-add syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add f-i f-v syn-mul f-a f-b f-i syn-mul syn-add syn-mul
    f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul syn-add f-i f-v syn-mul f-a f-b f-i syn-mul syn-add syn-mul
    f-i f-v syn-mul f-a syn-mul f-i f-v syn-mul f-b f-i syn-mul syn-mul
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul syn-add f-i f-v syn-mul f-a f-b f-i syn-mul ax-distrib f-i f-v
    syn-mul f-a syn-mul f-a f-i f-v syn-mul syn-mul f-i f-v syn-mul f-b
    f-i syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-i f-v
    syn-mul f-a syn-mul f-i f-a f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-i f-v syn-mul f-a syn-mul f-i f-v f-a syn-mul syn-mul f-i
    f-a f-v syn-mul syn-mul f-i f-v f-a ax-mul-assoc f-i f-i f-v f-a
    syn-mul f-a f-v syn-mul f-i ax-eq-refl f-v f-a ax-mul-comm ax-mul-cong
    lem-eq-trans f-i f-a f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul
    f-a f-i f-v syn-mul syn-mul f-i f-a f-v lem-mul-left-comm f-a f-a f-i
    f-v syn-mul f-i f-v syn-mul f-a ax-eq-refl f-i f-v syn-mul ax-eq-refl
    ax-mul-cong lem-eq-trans lem-eq-trans f-i f-v syn-mul f-b f-i syn-mul
    syn-mul f-i f-b f-i f-v syn-mul syn-mul syn-mul f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-i f-v syn-mul f-b f-i syn-mul syn-mul f-i
    f-v f-b f-i syn-mul syn-mul syn-mul f-i f-b f-i f-v syn-mul syn-mul
    syn-mul f-i f-v f-b f-i syn-mul ax-mul-assoc f-i f-i f-v f-b f-i
    syn-mul syn-mul f-b f-i f-v syn-mul syn-mul f-i ax-eq-refl f-v f-b f-i
    syn-mul syn-mul f-b f-v f-i syn-mul syn-mul f-b f-i f-v syn-mul
    syn-mul f-v f-b f-i lem-mul-left-comm f-b f-b f-v f-i syn-mul f-i f-v
    syn-mul f-b ax-eq-refl f-v f-i ax-mul-comm ax-mul-cong lem-eq-trans
    ax-mul-cong lem-eq-trans f-i f-b f-i f-v syn-mul syn-mul syn-mul f-b
    f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul f-i f-b f-i f-v syn-mul lem-mul-left-comm f-b f-b f-i f-i f-v
    syn-mul syn-mul f-i f-i f-v syn-mul syn-mul f-b ax-eq-refl f-i f-i f-v
    syn-mul syn-mul ax-eq-refl ax-mul-cong lem-eq-trans lem-eq-trans
    ax-add-cong lem-eq-trans f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v
    syn-mul syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans f-u f-a f-b
    f-i syn-mul syn-add syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    f-u f-a f-b f-i syn-mul syn-add syn-mul f-u f-a syn-mul f-u f-b f-i
    syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-u f-a f-b f-i syn-mul ax-distrib f-u f-a syn-mul f-a f-u
    syn-mul f-u f-b f-i syn-mul syn-mul f-b f-i f-u syn-mul syn-mul f-u
    f-a ax-mul-comm f-u f-b f-i syn-mul syn-mul f-b f-u f-i syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul f-u f-b f-i lem-mul-left-comm f-b
    f-b f-u f-i syn-mul f-i f-u syn-mul f-b ax-eq-refl f-u f-i ax-mul-comm
    ax-mul-cong lem-eq-trans ax-add-cong lem-eq-trans f-a f-u syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    ax-add-assoc f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul
    f-b f-i f-i f-v syn-mul syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add syn-add f-a f-u syn-mul f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    f-a f-i f-v syn-mul syn-mul ax-eq-refl f-b f-i f-i f-v syn-mul syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add syn-add f-a f-u syn-mul f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    f-b f-i f-i f-v syn-mul syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u
    syn-mul syn-mul lem-add-left-comm f-a f-u syn-mul f-a f-u syn-mul f-b
    f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add f-a f-u syn-mul ax-eq-refl f-b f-i f-i f-v syn-mul
    syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add ax-eq-refl
    ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add syn-add syn-add ax-eq-refl
    lem-eq-trans lem-eq-trans lem-eq-trans f-u f-a syn-mul f-i f-i syn-mul
    f-v f-b syn-mul syn-mul syn-add f-i f-u f-b syn-mul f-v f-a syn-mul
    syn-add syn-mul syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul
    f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add syn-add syn-add f-u f-a syn-mul f-i f-i syn-mul f-v f-b
    syn-mul syn-mul syn-add f-i f-u f-b syn-mul f-v f-a syn-mul syn-add
    syn-mul syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul
    f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add syn-add syn-add f-u f-a syn-mul f-i f-i syn-mul f-v f-b
    syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul syn-add f-i f-u f-b syn-mul f-v f-a syn-mul syn-add
    syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-u f-a syn-mul f-i f-i syn-mul f-v f-b syn-mul syn-mul
    syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul
    syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul
    syn-add f-u f-a syn-mul f-a f-u syn-mul f-i f-i syn-mul f-v f-b
    syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-u f-a
    syn-mul f-u f-a syn-mul f-a f-u syn-mul f-u f-u f-a f-a f-u ax-eq-refl
    f-a ax-eq-refl ax-mul-cong f-u f-a ax-mul-comm lem-eq-trans f-i f-i
    syn-mul f-v f-b syn-mul syn-mul f-i f-i syn-mul f-b f-v syn-mul
    syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-i f-i syn-mul f-i
    f-i syn-mul f-v f-b syn-mul f-b f-v syn-mul f-i f-i syn-mul f-i f-i
    syn-mul f-i f-i syn-mul f-i f-i f-i f-i f-i ax-eq-refl f-i ax-eq-refl
    ax-mul-cong f-i f-i syn-mul ax-eq-refl lem-eq-trans f-v f-b syn-mul
    f-v f-b syn-mul f-b f-v syn-mul f-v f-v f-b f-b f-v ax-eq-refl f-b
    ax-eq-refl ax-mul-cong f-v f-b ax-mul-comm lem-eq-trans ax-mul-cong
    f-i f-i syn-mul f-b f-v syn-mul syn-mul f-i f-b f-i f-v syn-mul
    syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-i f-i
    syn-mul f-b f-v syn-mul syn-mul f-i f-i f-b f-v syn-mul syn-mul
    syn-mul f-i f-b f-i f-v syn-mul syn-mul syn-mul f-i f-i f-b f-v
    syn-mul ax-mul-assoc f-i f-i f-i f-b f-v syn-mul syn-mul f-b f-i f-v
    syn-mul syn-mul f-i ax-eq-refl f-i f-b f-v syn-mul syn-mul f-b f-i f-v
    syn-mul syn-mul f-b f-i f-v syn-mul syn-mul f-i f-b f-v
    lem-mul-left-comm f-b f-b f-i f-v syn-mul f-i f-v syn-mul f-b
    ax-eq-refl f-i f-v syn-mul ax-eq-refl ax-mul-cong lem-eq-trans
    ax-mul-cong lem-eq-trans f-i f-b f-i f-v syn-mul syn-mul syn-mul f-b
    f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul f-i f-b f-i f-v syn-mul lem-mul-left-comm f-b f-b f-i f-i f-v
    syn-mul syn-mul f-i f-i f-v syn-mul syn-mul f-b ax-eq-refl f-i f-i f-v
    syn-mul syn-mul ax-eq-refl ax-mul-cong lem-eq-trans lem-eq-trans
    lem-eq-trans ax-add-cong f-a f-u syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans f-i f-u f-b syn-mul
    f-v f-a syn-mul syn-add syn-mul f-i f-a f-v syn-mul f-b f-u syn-mul
    syn-add syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add f-i f-i f-u f-b syn-mul f-v f-a syn-mul syn-add f-a
    f-v syn-mul f-b f-u syn-mul syn-add f-i ax-eq-refl f-u f-b syn-mul f-v
    f-a syn-mul syn-add f-b f-u syn-mul f-a f-v syn-mul syn-add f-a f-v
    syn-mul f-b f-u syn-mul syn-add f-u f-b syn-mul f-b f-u syn-mul f-v
    f-a syn-mul f-a f-v syn-mul f-u f-b syn-mul f-u f-b syn-mul f-b f-u
    syn-mul f-u f-u f-b f-b f-u ax-eq-refl f-b ax-eq-refl ax-mul-cong f-u
    f-b ax-mul-comm lem-eq-trans f-v f-a syn-mul f-v f-a syn-mul f-a f-v
    syn-mul f-v f-v f-a f-a f-v ax-eq-refl f-a ax-eq-refl ax-mul-cong f-v
    f-a ax-mul-comm lem-eq-trans ax-add-cong f-b f-u syn-mul f-a f-v
    syn-mul ax-add-comm lem-eq-trans ax-mul-cong f-i f-a f-v syn-mul f-b
    f-u syn-mul syn-add syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add f-i f-a f-v syn-mul f-b f-u syn-mul syn-add
    syn-mul f-i f-a f-v syn-mul syn-mul f-i f-b f-u syn-mul syn-mul
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-i f-a f-v syn-mul f-b f-u syn-mul ax-distrib f-i f-a f-v
    syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-i f-b f-u syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul f-i f-a f-v syn-mul syn-mul f-a
    f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-i f-a f-v
    lem-mul-left-comm f-a f-a f-i f-v syn-mul f-i f-v syn-mul f-a
    ax-eq-refl f-i f-v syn-mul ax-eq-refl ax-mul-cong lem-eq-trans f-i f-b
    f-u syn-mul syn-mul f-b f-i f-u syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul f-i f-b f-u lem-mul-left-comm f-b f-b f-i f-u syn-mul f-i f-u
    syn-mul f-b ax-eq-refl f-i f-u syn-mul ax-eq-refl ax-mul-cong
    lem-eq-trans ax-add-cong lem-eq-trans f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans
    ax-add-cong f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add syn-add f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add f-a f-u syn-mul f-b f-i f-i f-v syn-mul
    syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add syn-add f-a f-u syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add syn-add f-a f-u syn-mul f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add ax-add-assoc f-a f-u syn-mul f-a f-u syn-mul
    f-b f-i f-i f-v syn-mul syn-mul syn-mul f-a f-i f-v syn-mul syn-mul
    f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul
    syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add f-a f-u syn-mul ax-eq-refl f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-b f-i f-i f-v
    syn-mul syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i
    f-v syn-mul syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i
    f-u syn-mul syn-mul syn-add f-b f-i f-i f-v syn-mul syn-mul syn-mul
    f-b f-i f-u syn-mul syn-mul syn-add f-a f-i f-v syn-mul syn-mul
    ax-eq-refl f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-i
    f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add syn-add f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-i f-v syn-mul syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add syn-add f-a f-u syn-mul f-b f-i f-i
    f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add f-a f-i f-v syn-mul syn-mul ax-eq-refl f-a f-u syn-mul f-b f-i
    f-i f-v syn-mul syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add
    syn-add ax-eq-refl ax-add-cong lem-eq-trans lem-eq-trans lem-eq-trans
    lem-eq-sym lem-eq-trans f-u f-a syn-mul f-i f-i syn-mul f-v f-b
    syn-mul syn-mul syn-add f-u f-a syn-mul syn-1 syn-neg f-v f-b syn-mul
    syn-mul syn-add f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul
    f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul f-u f-a syn-mul
    f-u f-a syn-mul f-i f-i syn-mul f-v f-b syn-mul syn-mul syn-1 syn-neg
    f-v f-b syn-mul syn-mul f-u f-a syn-mul ax-eq-refl f-i f-i syn-mul
    syn-1 syn-neg f-v f-b syn-mul f-v f-b syn-mul thm-f83i-mul-re-im.1 f-v
    f-b syn-mul ax-eq-refl ax-mul-cong ax-add-cong f-i f-u f-b syn-mul f-v
    f-a syn-mul syn-add syn-mul ax-eq-refl ax-add-cong lem-eq-trans f-u
    f-a syn-mul syn-1 syn-neg f-v f-b syn-mul syn-mul syn-add f-i f-u f-b
    syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add syn-add f-u f-a syn-mul f-v f-b syn-mul
    syn-sub f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul syn-add
    f-u f-a syn-mul syn-1 syn-neg f-v f-b syn-mul syn-mul syn-add f-i f-u
    f-b syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-a f-u syn-mul
    f-b f-v syn-mul syn-neg syn-add f-a f-i f-v syn-mul syn-mul f-b f-i
    f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-a
    f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg
    syn-add syn-add syn-add f-u f-a syn-mul syn-1 syn-neg f-v f-b syn-mul
    syn-mul syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-i
    f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-u f-a syn-mul syn-1
    syn-neg f-v f-b syn-mul syn-mul syn-add f-a f-u syn-mul f-b f-v
    syn-mul syn-neg syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg
    syn-add f-u f-a syn-mul f-a f-u syn-mul syn-1 syn-neg f-v f-b syn-mul
    syn-mul f-b f-v syn-mul syn-neg f-u f-a syn-mul f-u f-a syn-mul f-a
    f-u syn-mul f-u f-u f-a f-a f-u ax-eq-refl f-a ax-eq-refl ax-mul-cong
    f-u f-a ax-mul-comm lem-eq-trans syn-1 syn-neg f-v f-b syn-mul syn-mul
    syn-1 syn-neg f-b f-v syn-mul syn-mul f-b f-v syn-mul syn-neg syn-1
    syn-neg syn-1 syn-neg f-v f-b syn-mul f-b f-v syn-mul syn-1 syn-neg
    syn-1 syn-neg syn-1 syn-neg syn-1 syn-1 syn-1 ax-eq-refl ax-neg-cong
    syn-1 syn-neg ax-eq-refl lem-eq-trans f-v f-b syn-mul f-v f-b syn-mul
    f-b f-v syn-mul f-v f-v f-b f-b f-v ax-eq-refl f-b ax-eq-refl
    ax-mul-cong f-v f-b ax-mul-comm lem-eq-trans ax-mul-cong syn-1 syn-neg
    f-b f-v syn-mul syn-mul syn-1 f-b f-v syn-mul syn-mul syn-neg f-b f-v
    syn-mul syn-neg syn-1 f-b f-v syn-mul lem-mul-neg-l syn-1 f-b f-v
    syn-mul syn-mul f-b f-v syn-mul f-b f-v syn-mul lem-one-mul
    ax-neg-cong lem-eq-trans lem-eq-trans ax-add-cong f-a f-u syn-mul f-b
    f-v syn-mul syn-neg syn-add ax-eq-refl lem-eq-trans f-i f-u f-b
    syn-mul f-v f-a syn-mul syn-add syn-mul f-i f-a f-v syn-mul f-b f-u
    syn-mul syn-add syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add f-i f-i f-u f-b syn-mul f-v f-a syn-mul
    syn-add f-a f-v syn-mul f-b f-u syn-mul syn-add f-i ax-eq-refl f-u f-b
    syn-mul f-v f-a syn-mul syn-add f-b f-u syn-mul f-a f-v syn-mul
    syn-add f-a f-v syn-mul f-b f-u syn-mul syn-add f-u f-b syn-mul f-b
    f-u syn-mul f-v f-a syn-mul f-a f-v syn-mul f-u f-b syn-mul f-u f-b
    syn-mul f-b f-u syn-mul f-u f-u f-b f-b f-u ax-eq-refl f-b ax-eq-refl
    ax-mul-cong f-u f-b ax-mul-comm lem-eq-trans f-v f-a syn-mul f-v f-a
    syn-mul f-a f-v syn-mul f-v f-v f-a f-a f-v ax-eq-refl f-a ax-eq-refl
    ax-mul-cong f-v f-a ax-mul-comm lem-eq-trans ax-add-cong f-b f-u
    syn-mul f-a f-v syn-mul ax-add-comm lem-eq-trans ax-mul-cong f-i f-a
    f-v syn-mul f-b f-u syn-mul syn-add syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-i f-a f-v syn-mul f-b
    f-u syn-mul syn-add syn-mul f-i f-a f-v syn-mul syn-mul f-i f-b f-u
    syn-mul syn-mul syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add f-i f-a f-v syn-mul f-b f-u syn-mul ax-distrib
    f-i f-a f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-i f-b f-u
    syn-mul syn-mul f-b f-i f-u syn-mul syn-mul f-i f-a f-v syn-mul
    syn-mul f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-i
    f-a f-v lem-mul-left-comm f-a f-a f-i f-v syn-mul f-i f-v syn-mul f-a
    ax-eq-refl f-i f-v syn-mul ax-eq-refl ax-mul-cong lem-eq-trans f-i f-b
    f-u syn-mul syn-mul f-b f-i f-u syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul f-i f-b f-u lem-mul-left-comm f-b f-b f-i f-u syn-mul f-i f-u
    syn-mul f-b ax-eq-refl f-i f-u syn-mul ax-eq-refl ax-mul-cong
    lem-eq-trans ax-add-cong lem-eq-trans f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans
    ax-add-cong f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-i
    f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a
    f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add syn-add f-a f-u syn-mul f-b f-v syn-mul
    syn-neg syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg f-a
    f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    syn-add f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a
    f-u syn-mul f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add ax-add-assoc f-a f-u syn-mul f-a f-u
    syn-mul f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul syn-mul f-b f-i
    f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add f-a
    f-u syn-mul ax-eq-refl f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v
    syn-mul syn-mul f-b f-v syn-mul syn-neg f-b f-i f-u syn-mul syn-mul
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul f-b f-v syn-mul syn-neg syn-add syn-add f-b f-v syn-mul
    syn-neg f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-v syn-mul syn-neg f-b f-i f-u syn-mul syn-mul syn-add
    f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-i
    f-v syn-mul syn-mul ax-eq-refl f-b f-v syn-mul syn-neg f-b f-i f-u
    syn-mul syn-mul ax-add-comm ax-add-cong lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a
    f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add syn-add f-a f-u syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add
    lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add f-a f-i f-v syn-mul syn-mul
    ax-eq-refl f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add ax-eq-refl ax-add-cong lem-eq-trans
    lem-eq-trans lem-eq-trans f-u f-a syn-mul f-v f-b syn-mul syn-sub f-i
    f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul syn-add f-a f-i f-v
    syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v
    syn-mul syn-neg syn-add syn-add syn-add f-u f-a syn-mul f-v f-b
    syn-mul syn-sub f-i f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul
    syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-i f-v
    syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a f-i
    f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b
    f-v syn-mul syn-neg syn-add syn-add syn-add f-u f-a syn-mul f-v f-b
    syn-mul syn-sub f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-i
    f-u f-b syn-mul f-v f-a syn-mul syn-add syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-u f-a syn-mul f-v f-b
    syn-mul syn-sub f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a
    f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
    syn-mul syn-sub f-u f-a syn-mul f-v f-b syn-mul syn-neg syn-add f-a
    f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
    syn-mul df-sub f-u f-a syn-mul f-a f-u syn-mul f-v f-b syn-mul syn-neg
    f-b f-v syn-mul syn-neg f-u f-a syn-mul f-u f-a syn-mul f-a f-u
    syn-mul f-u f-u f-a f-a f-u ax-eq-refl f-a ax-eq-refl ax-mul-cong f-u
    f-a ax-mul-comm lem-eq-trans f-v f-b syn-mul syn-neg f-b f-v syn-mul
    syn-neg f-b f-v syn-mul syn-neg f-v f-b syn-mul f-b f-v syn-mul f-v
    f-b syn-mul f-v f-b syn-mul f-b f-v syn-mul f-v f-v f-b f-b f-v
    ax-eq-refl f-b ax-eq-refl ax-mul-cong f-v f-b ax-mul-comm lem-eq-trans
    ax-neg-cong f-b f-v syn-mul syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-a f-u syn-mul f-b f-v syn-mul syn-neg
    syn-add ax-eq-refl lem-eq-trans f-i f-u f-b syn-mul f-v f-a syn-mul
    syn-add syn-mul f-i f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul
    f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-i
    f-i f-u f-b syn-mul f-v f-a syn-mul syn-add f-a f-v syn-mul f-b f-u
    syn-mul syn-add f-i ax-eq-refl f-u f-b syn-mul f-v f-a syn-mul syn-add
    f-b f-u syn-mul f-a f-v syn-mul syn-add f-a f-v syn-mul f-b f-u
    syn-mul syn-add f-u f-b syn-mul f-b f-u syn-mul f-v f-a syn-mul f-a
    f-v syn-mul f-u f-b syn-mul f-u f-b syn-mul f-b f-u syn-mul f-u f-u
    f-b f-b f-u ax-eq-refl f-b ax-eq-refl ax-mul-cong f-u f-b ax-mul-comm
    lem-eq-trans f-v f-a syn-mul f-v f-a syn-mul f-a f-v syn-mul f-v f-v
    f-a f-a f-v ax-eq-refl f-a ax-eq-refl ax-mul-cong f-v f-a ax-mul-comm
    lem-eq-trans ax-add-cong f-b f-u syn-mul f-a f-v syn-mul ax-add-comm
    lem-eq-trans ax-mul-cong f-i f-a f-v syn-mul f-b f-u syn-mul syn-add
    syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    syn-add f-i f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul f-i f-a
    f-v syn-mul syn-mul f-i f-b f-u syn-mul syn-mul syn-add f-a f-i f-v
    syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add f-i f-a f-v
    syn-mul f-b f-u syn-mul ax-distrib f-i f-a f-v syn-mul syn-mul f-a f-i
    f-v syn-mul syn-mul f-i f-b f-u syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul f-i f-a f-v syn-mul syn-mul f-a f-i f-v syn-mul syn-mul f-a
    f-i f-v syn-mul syn-mul f-i f-a f-v lem-mul-left-comm f-a f-a f-i f-v
    syn-mul f-i f-v syn-mul f-a ax-eq-refl f-i f-v syn-mul ax-eq-refl
    ax-mul-cong lem-eq-trans f-i f-b f-u syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul f-b f-i f-u syn-mul syn-mul f-i f-b f-u
    lem-mul-left-comm f-b f-b f-i f-u syn-mul f-i f-u syn-mul f-b
    ax-eq-refl f-i f-u syn-mul ax-eq-refl ax-mul-cong lem-eq-trans
    ax-add-cong lem-eq-trans f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans
    ax-add-cong f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-i
    f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a
    f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add syn-add f-a f-u syn-mul f-b f-v syn-mul
    syn-neg syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul syn-add syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg f-a
    f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add
    syn-add f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a
    f-u syn-mul f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul syn-add ax-add-assoc f-a f-u syn-mul f-a f-u
    syn-mul f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul syn-mul f-b f-i
    f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b
    f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add f-a
    f-u syn-mul ax-eq-refl f-b f-v syn-mul syn-neg f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul syn-add syn-add f-a f-i f-v
    syn-mul syn-mul f-b f-v syn-mul syn-neg f-b f-i f-u syn-mul syn-mul
    syn-add syn-add f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul
    syn-mul f-b f-v syn-mul syn-neg syn-add syn-add f-b f-v syn-mul
    syn-neg f-a f-i f-v syn-mul syn-mul f-b f-i f-u syn-mul syn-mul
    lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-v syn-mul syn-neg f-b f-i f-u syn-mul syn-mul syn-add
    f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-i
    f-v syn-mul syn-mul ax-eq-refl f-b f-v syn-mul syn-neg f-b f-i f-u
    syn-mul syn-mul ax-add-comm ax-add-cong lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-u syn-mul f-a f-i f-v syn-mul syn-mul f-b f-i f-u
    syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a
    f-i f-v syn-mul syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add syn-add f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add syn-add f-a f-u syn-mul f-a f-i f-v syn-mul
    syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul syn-neg syn-add
    lem-add-left-comm f-a f-i f-v syn-mul syn-mul f-a f-i f-v syn-mul
    syn-mul f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul
    f-b f-v syn-mul syn-neg syn-add syn-add f-a f-i f-v syn-mul syn-mul
    ax-eq-refl f-a f-u syn-mul f-b f-i f-u syn-mul syn-mul f-b f-v syn-mul
    syn-neg syn-add syn-add ax-eq-refl ax-add-cong lem-eq-trans
    lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans lem-eq-trans $.
$}

$( Brahmagupta-Fibonacci Identity: `(u*a - v*b)^2 + (u*b + v*a)^2 = (u^2 + v^2)*(a^2 + b^2)` $)
$( proved unconditionally from the 9 commutative-ring axioms.               $)
thm-brahmagupta-fibonacci $p |- ( ( sq ( ( ( u * a ) - ( v * b ) ) ) + sq ( ( ( u * b ) + ( v * a ) ) ) ) = ( ( sq ( u ) + sq ( v ) ) * ( sq ( a ) + sq ( b ) ) ) ) $=
  f-u f-a syn-mul f-v f-b syn-mul syn-sub syn-sq f-u f-b syn-mul f-v f-a
  syn-mul syn-add syn-sq syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add syn-add f-u syn-sq f-v syn-sq syn-add f-a syn-sq f-b syn-sq
  syn-add syn-mul f-u f-a syn-mul f-v f-b syn-mul syn-sub syn-sq f-u f-b
  syn-mul f-v f-a syn-mul syn-add syn-sq syn-add f-a f-a f-u f-u syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-u f-a syn-mul f-v f-b syn-mul syn-sub syn-sq
  f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add
  syn-add f-u f-b syn-mul f-v f-a syn-mul syn-add syn-sq f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-u f-a syn-mul f-v f-b syn-mul
  syn-sub syn-sq f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-u
  syn-mul f-b f-v syn-mul syn-neg syn-add syn-mul f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-u f-a syn-mul
  f-v f-b syn-mul syn-sub syn-sq f-u f-a syn-mul f-v f-b syn-mul syn-sub
  f-u f-a syn-mul f-v f-b syn-mul syn-sub syn-mul f-a f-u syn-mul f-b
  f-v syn-mul syn-neg syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-add syn-mul f-u f-a syn-mul f-v f-b syn-mul syn-sub df-sq f-u f-a
  syn-mul f-v f-b syn-mul syn-sub f-a f-u syn-mul f-b f-v syn-mul
  syn-neg syn-add f-u f-a syn-mul f-v f-b syn-mul syn-sub f-a f-u
  syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
  syn-mul syn-sub f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a
  f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
  syn-mul syn-sub f-u f-a syn-mul f-v f-b syn-mul syn-neg syn-add f-a
  f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
  syn-mul df-sub f-u f-a syn-mul f-a f-u syn-mul f-v f-b syn-mul syn-neg
  f-b f-v syn-mul syn-neg f-u f-a syn-mul f-u f-a syn-mul f-a f-u
  syn-mul f-u f-u f-a f-a f-u ax-eq-refl f-a ax-eq-refl ax-mul-cong f-u
  f-a ax-mul-comm lem-eq-trans f-v f-b syn-mul syn-neg f-b f-v syn-mul
  syn-neg f-b f-v syn-mul syn-neg f-v f-b syn-mul f-b f-v syn-mul f-v
  f-b syn-mul f-v f-b syn-mul f-b f-v syn-mul f-v f-v f-b f-b f-v
  ax-eq-refl f-b ax-eq-refl ax-mul-cong f-v f-b ax-mul-comm lem-eq-trans
  ax-neg-cong f-b f-v syn-mul syn-neg ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-add ax-eq-refl lem-eq-trans f-u f-a syn-mul f-v f-b syn-mul
  syn-sub f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-u
  syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
  syn-mul syn-sub f-u f-a syn-mul f-v f-b syn-mul syn-neg syn-add f-a
  f-u syn-mul f-b f-v syn-mul syn-neg syn-add f-u f-a syn-mul f-v f-b
  syn-mul df-sub f-u f-a syn-mul f-a f-u syn-mul f-v f-b syn-mul syn-neg
  f-b f-v syn-mul syn-neg f-u f-a syn-mul f-u f-a syn-mul f-a f-u
  syn-mul f-u f-u f-a f-a f-u ax-eq-refl f-a ax-eq-refl ax-mul-cong f-u
  f-a ax-mul-comm lem-eq-trans f-v f-b syn-mul syn-neg f-b f-v syn-mul
  syn-neg f-b f-v syn-mul syn-neg f-v f-b syn-mul f-b f-v syn-mul f-v
  f-b syn-mul f-v f-b syn-mul f-b f-v syn-mul f-v f-v f-b f-b f-v
  ax-eq-refl f-b ax-eq-refl ax-mul-cong f-v f-b ax-mul-comm lem-eq-trans
  ax-neg-cong f-b f-v syn-mul syn-neg ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-add ax-eq-refl lem-eq-trans ax-mul-cong lem-eq-trans f-a f-u
  syn-mul f-b f-v syn-mul syn-neg syn-add f-a f-u syn-mul f-b f-v
  syn-mul syn-neg syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-u syn-mul f-b f-v syn-mul
  syn-neg syn-add f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add
  syn-mul f-a f-u syn-mul f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-add syn-mul f-b f-v syn-mul syn-neg f-a f-u syn-mul f-b f-v
  syn-mul syn-neg syn-add syn-mul syn-add f-a f-a f-u f-u syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg
  syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add f-a f-u syn-mul f-b f-v
  syn-mul syn-neg f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add
  lem-distrib-r f-a f-u syn-mul f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg syn-add f-b f-v syn-mul syn-neg
  f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add f-a f-u syn-mul f-a f-u syn-mul f-b f-v syn-mul
  syn-neg syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg syn-add f-a f-u syn-mul f-a f-u syn-mul f-b f-v syn-mul
  syn-neg syn-add syn-mul f-a f-u syn-mul f-a f-u syn-mul syn-mul f-a
  f-u syn-mul f-b f-v syn-mul syn-neg syn-mul syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg syn-add f-a f-u syn-mul f-a f-u syn-mul f-b f-v syn-mul
  syn-neg ax-distrib f-a f-u syn-mul f-a f-u syn-mul syn-mul f-a f-a f-u
  f-u syn-mul syn-mul syn-mul f-a f-u syn-mul f-b f-v syn-mul syn-neg
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-u
  syn-mul f-a f-u syn-mul syn-mul f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-u syn-mul f-a
  f-u syn-mul syn-mul f-a f-u f-a f-u syn-mul syn-mul syn-mul f-a f-a
  f-u f-u syn-mul syn-mul syn-mul f-a f-u f-a f-u syn-mul ax-mul-assoc
  f-a f-a f-u f-a f-u syn-mul syn-mul f-a f-u f-u syn-mul syn-mul f-a
  ax-eq-refl f-u f-a f-u syn-mul syn-mul f-a f-u f-u syn-mul syn-mul f-a
  f-u f-u syn-mul syn-mul f-u f-a f-u lem-mul-left-comm f-a f-a f-u f-u
  syn-mul f-u f-u syn-mul f-a ax-eq-refl f-u f-u syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans f-a f-a f-u f-u
  syn-mul syn-mul syn-mul ax-eq-refl lem-eq-trans f-a f-u syn-mul f-b
  f-v syn-mul syn-neg syn-mul f-a f-u syn-mul f-b f-v syn-mul syn-mul
  syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-u
  syn-mul f-b f-v syn-mul lem-mul-neg-r f-a f-u syn-mul f-b f-v syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-u syn-mul f-b
  f-v syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b
  f-u f-v syn-mul syn-mul syn-mul f-a f-u syn-mul f-b f-v syn-mul
  syn-mul f-a f-u f-b f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-u f-b f-v syn-mul ax-mul-assoc f-a f-a
  f-u f-b f-v syn-mul syn-mul f-b f-u f-v syn-mul syn-mul f-a ax-eq-refl
  f-u f-b f-v syn-mul syn-mul f-b f-u f-v syn-mul syn-mul f-b f-u f-v
  syn-mul syn-mul f-u f-b f-v lem-mul-left-comm f-b f-b f-u f-v syn-mul
  f-u f-v syn-mul f-b ax-eq-refl f-u f-v syn-mul ax-eq-refl ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans f-a f-b f-u f-v syn-mul syn-mul
  syn-mul ax-eq-refl lem-eq-trans ax-neg-cong lem-eq-trans ax-add-cong
  lem-eq-trans f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg syn-add ax-eq-refl lem-eq-trans f-b
  f-v syn-mul syn-neg f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add f-b
  f-v syn-mul syn-neg f-a f-u syn-mul f-b f-v syn-mul syn-neg syn-add
  syn-mul f-b f-v syn-mul syn-neg f-a f-u syn-mul syn-mul f-b f-v
  syn-mul syn-neg f-b f-v syn-mul syn-neg syn-mul syn-add f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add f-b f-v syn-mul syn-neg f-a f-u syn-mul f-b f-v
  syn-mul syn-neg ax-distrib f-b f-v syn-mul syn-neg f-a f-u syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-v
  syn-mul syn-neg f-b f-v syn-mul syn-neg syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul f-b f-v syn-mul syn-neg f-a f-u syn-mul
  syn-mul f-b f-v syn-mul f-a f-u syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-v syn-mul f-a f-u syn-mul
  lem-mul-neg-l f-b f-v syn-mul f-a f-u syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-v syn-mul f-a f-u syn-mul syn-mul f-b
  f-a f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-v syn-mul f-a f-u syn-mul syn-mul f-b f-v f-a f-u
  syn-mul syn-mul syn-mul f-b f-a f-u f-v syn-mul syn-mul syn-mul f-b
  f-v f-a f-u syn-mul ax-mul-assoc f-b f-b f-v f-a f-u syn-mul syn-mul
  f-a f-u f-v syn-mul syn-mul f-b ax-eq-refl f-v f-a f-u syn-mul syn-mul
  f-a f-v f-u syn-mul syn-mul f-a f-u f-v syn-mul syn-mul f-v f-a f-u
  lem-mul-left-comm f-a f-a f-v f-u syn-mul f-u f-v syn-mul f-a
  ax-eq-refl f-v f-u ax-mul-comm ax-mul-cong lem-eq-trans ax-mul-cong
  lem-eq-trans f-b f-a f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-a f-u f-v syn-mul lem-mul-left-comm f-a f-a f-b f-u f-v syn-mul
  syn-mul f-b f-u f-v syn-mul syn-mul f-a ax-eq-refl f-b f-u f-v syn-mul
  syn-mul ax-eq-refl ax-mul-cong lem-eq-trans lem-eq-trans ax-neg-cong
  lem-eq-trans f-b f-v syn-mul syn-neg f-b f-v syn-mul syn-neg syn-mul
  f-b f-v syn-mul f-b f-v syn-mul syn-mul f-b f-b f-v f-v syn-mul
  syn-mul syn-mul f-b f-v syn-mul f-b f-v syn-mul lem-neg-mul-neg f-b
  f-v syn-mul f-b f-v syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul f-b f-v syn-mul f-b
  f-v syn-mul syn-mul f-b f-v f-b f-v syn-mul syn-mul syn-mul f-b f-b
  f-v f-v syn-mul syn-mul syn-mul f-b f-v f-b f-v syn-mul ax-mul-assoc
  f-b f-b f-v f-b f-v syn-mul syn-mul f-b f-v f-v syn-mul syn-mul f-b
  ax-eq-refl f-v f-b f-v syn-mul syn-mul f-b f-v f-v syn-mul syn-mul f-b
  f-v f-v syn-mul syn-mul f-v f-b f-v lem-mul-left-comm f-b f-b f-v f-v
  syn-mul f-v f-v syn-mul f-b ax-eq-refl f-v f-v syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans f-b f-b f-v f-v
  syn-mul syn-mul syn-mul ax-eq-refl lem-eq-trans lem-eq-trans
  ax-add-cong lem-eq-trans f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add ax-eq-refl
  lem-eq-trans ax-add-cong lem-eq-trans f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add ax-add-assoc f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul ax-eq-refl f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add ax-eq-refl ax-add-cong lem-eq-trans f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans lem-eq-trans f-u f-b syn-mul f-v f-a syn-mul
  syn-add syn-sq f-a f-v syn-mul f-b f-u syn-mul syn-add f-a f-v syn-mul
  f-b f-u syn-mul syn-add syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-u f-b syn-mul f-v f-a syn-mul syn-add syn-sq
  f-u f-b syn-mul f-v f-a syn-mul syn-add f-u f-b syn-mul f-v f-a
  syn-mul syn-add syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add f-a
  f-v syn-mul f-b f-u syn-mul syn-add syn-mul f-u f-b syn-mul f-v f-a
  syn-mul syn-add df-sq f-u f-b syn-mul f-v f-a syn-mul syn-add f-a f-v
  syn-mul f-b f-u syn-mul syn-add f-u f-b syn-mul f-v f-a syn-mul
  syn-add f-a f-v syn-mul f-b f-u syn-mul syn-add f-u f-b syn-mul f-v
  f-a syn-mul syn-add f-b f-u syn-mul f-a f-v syn-mul syn-add f-a f-v
  syn-mul f-b f-u syn-mul syn-add f-u f-b syn-mul f-b f-u syn-mul f-v
  f-a syn-mul f-a f-v syn-mul f-u f-b syn-mul f-u f-b syn-mul f-b f-u
  syn-mul f-u f-u f-b f-b f-u ax-eq-refl f-b ax-eq-refl ax-mul-cong f-u
  f-b ax-mul-comm lem-eq-trans f-v f-a syn-mul f-v f-a syn-mul f-a f-v
  syn-mul f-v f-v f-a f-a f-v ax-eq-refl f-a ax-eq-refl ax-mul-cong f-v
  f-a ax-mul-comm lem-eq-trans ax-add-cong f-b f-u syn-mul f-a f-v
  syn-mul ax-add-comm lem-eq-trans f-u f-b syn-mul f-v f-a syn-mul
  syn-add f-b f-u syn-mul f-a f-v syn-mul syn-add f-a f-v syn-mul f-b
  f-u syn-mul syn-add f-u f-b syn-mul f-b f-u syn-mul f-v f-a syn-mul
  f-a f-v syn-mul f-u f-b syn-mul f-u f-b syn-mul f-b f-u syn-mul f-u
  f-u f-b f-b f-u ax-eq-refl f-b ax-eq-refl ax-mul-cong f-u f-b
  ax-mul-comm lem-eq-trans f-v f-a syn-mul f-v f-a syn-mul f-a f-v
  syn-mul f-v f-v f-a f-a f-v ax-eq-refl f-a ax-eq-refl ax-mul-cong f-v
  f-a ax-mul-comm lem-eq-trans ax-add-cong f-b f-u syn-mul f-a f-v
  syn-mul ax-add-comm lem-eq-trans ax-mul-cong lem-eq-trans f-a f-v
  syn-mul f-b f-u syn-mul syn-add f-a f-v syn-mul f-b f-u syn-mul
  syn-add syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-v syn-mul f-b
  f-u syn-mul syn-add f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul
  f-a f-v syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul f-b
  f-u syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul syn-add
  f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add f-a f-v syn-mul
  f-b f-u syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add lem-distrib-r
  f-a f-v syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-add f-b f-u syn-mul f-a f-v syn-mul f-b f-u syn-mul
  syn-add syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul syn-add f-a f-v syn-mul f-a f-v syn-mul
  f-b f-u syn-mul syn-add syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-add f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-add f-a f-v syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add
  syn-mul f-a f-v syn-mul f-a f-v syn-mul syn-mul f-a f-v syn-mul f-b
  f-u syn-mul syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-add f-a f-v syn-mul f-a
  f-v syn-mul f-b f-u syn-mul ax-distrib f-a f-v syn-mul f-a f-v syn-mul
  syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-v syn-mul f-b
  f-u syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-v
  syn-mul f-a f-v syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-v syn-mul f-a
  f-v syn-mul syn-mul f-a f-v f-a f-v syn-mul syn-mul syn-mul f-a f-a
  f-v f-v syn-mul syn-mul syn-mul f-a f-v f-a f-v syn-mul ax-mul-assoc
  f-a f-a f-v f-a f-v syn-mul syn-mul f-a f-v f-v syn-mul syn-mul f-a
  ax-eq-refl f-v f-a f-v syn-mul syn-mul f-a f-v f-v syn-mul syn-mul f-a
  f-v f-v syn-mul syn-mul f-v f-a f-v lem-mul-left-comm f-a f-a f-v f-v
  syn-mul f-v f-v syn-mul f-a ax-eq-refl f-v f-v syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans f-a f-a f-v f-v
  syn-mul syn-mul syn-mul ax-eq-refl lem-eq-trans f-a f-v syn-mul f-b
  f-u syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b
  f-u f-v syn-mul syn-mul syn-mul f-a f-v syn-mul f-b f-u syn-mul
  syn-mul f-a f-v f-b f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-v f-b f-u syn-mul ax-mul-assoc f-a f-a
  f-v f-b f-u syn-mul syn-mul f-b f-u f-v syn-mul syn-mul f-a ax-eq-refl
  f-v f-b f-u syn-mul syn-mul f-b f-v f-u syn-mul syn-mul f-b f-u f-v
  syn-mul syn-mul f-v f-b f-u lem-mul-left-comm f-b f-b f-v f-u syn-mul
  f-u f-v syn-mul f-b ax-eq-refl f-v f-u ax-mul-comm ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans f-a f-b f-u f-v syn-mul syn-mul
  syn-mul ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-add ax-eq-refl lem-eq-trans f-b f-u syn-mul f-a f-v syn-mul f-b
  f-u syn-mul syn-add syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-b f-u syn-mul f-a f-v syn-mul f-b f-u syn-mul syn-add
  syn-mul f-b f-u syn-mul f-a f-v syn-mul syn-mul f-b f-u syn-mul f-b
  f-u syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add f-b f-u syn-mul f-a
  f-v syn-mul f-b f-u syn-mul ax-distrib f-b f-u syn-mul f-a f-v syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-u syn-mul f-b
  f-u syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-u
  syn-mul f-a f-v syn-mul syn-mul f-b f-a f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-u syn-mul f-a
  f-v syn-mul syn-mul f-b f-u f-a f-v syn-mul syn-mul syn-mul f-b f-a
  f-u f-v syn-mul syn-mul syn-mul f-b f-u f-a f-v syn-mul ax-mul-assoc
  f-b f-b f-u f-a f-v syn-mul syn-mul f-a f-u f-v syn-mul syn-mul f-b
  ax-eq-refl f-u f-a f-v syn-mul syn-mul f-a f-u f-v syn-mul syn-mul f-a
  f-u f-v syn-mul syn-mul f-u f-a f-v lem-mul-left-comm f-a f-a f-u f-v
  syn-mul f-u f-v syn-mul f-a ax-eq-refl f-u f-v syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans f-b f-a f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-a f-u f-v syn-mul
  lem-mul-left-comm f-a f-a f-b f-u f-v syn-mul syn-mul f-b f-u f-v
  syn-mul syn-mul f-a ax-eq-refl f-b f-u f-v syn-mul syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans lem-eq-trans f-b f-u syn-mul f-b f-u syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-u syn-mul f-b f-u syn-mul syn-mul f-b
  f-u f-b f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-u f-b f-u syn-mul ax-mul-assoc f-b f-b f-u f-b f-u
  syn-mul syn-mul f-b f-u f-u syn-mul syn-mul f-b ax-eq-refl f-u f-b f-u
  syn-mul syn-mul f-b f-u f-u syn-mul syn-mul f-b f-u f-u syn-mul
  syn-mul f-u f-b f-u lem-mul-left-comm f-b f-b f-u f-u syn-mul f-u f-u
  syn-mul f-b ax-eq-refl f-u f-u syn-mul ax-eq-refl ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans f-b f-b f-u f-u syn-mul syn-mul
  syn-mul ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add ax-add-assoc f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-a
  f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add f-a f-b f-u f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul ax-eq-refl f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add ax-eq-refl ax-add-cong lem-eq-trans f-a f-a
  f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans lem-eq-trans ax-add-cong f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add syn-add syn-add f-a f-a f-u f-u syn-mul
  syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add
  syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add
  syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add
  syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-a
  f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add syn-add ax-add-assoc f-a f-a f-u f-u syn-mul
  syn-mul syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add
  f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul ax-eq-refl f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add
  f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add f-a f-b f-u f-v syn-mul
  syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add f-a f-b f-u
  f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add syn-add syn-add ax-add-assoc f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add
  syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul syn-neg ax-eq-refl f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add
  syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add syn-add syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul syn-add syn-add syn-add syn-add f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul
  syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add
  syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add syn-add syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul syn-add syn-add syn-add ax-add-assoc f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v syn-mul syn-mul
  syn-mul syn-neg f-b f-b f-v f-v syn-mul syn-mul syn-mul f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul syn-add syn-add syn-add syn-add f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add
  syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg
  ax-eq-refl f-b f-b f-v f-v syn-mul syn-mul syn-mul f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul syn-add syn-add syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add syn-add f-b f-b f-v f-v syn-mul
  syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add
  lem-add-left-comm f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul
  syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add
  syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul ax-eq-refl f-b f-b f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add
  syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-b f-b
  f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add lem-add-left-comm f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-b f-u f-v syn-mul syn-mul syn-mul ax-eq-refl f-b f-b f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul syn-add syn-add f-a f-b f-u f-v syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul syn-add syn-add f-a f-b f-u f-v syn-mul
  syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add f-b f-b f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul lem-add-left-comm f-a f-b f-u f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add f-a f-b f-u f-v syn-mul syn-mul
  syn-mul ax-eq-refl f-b f-b f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul ax-add-comm ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans ax-add-cong
  lem-eq-trans f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-a
  f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add syn-add f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add
  lem-add-left-comm f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  syn-neg f-a f-b f-u f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add syn-add
  f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul ax-eq-refl f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul
  syn-mul syn-mul syn-add syn-add lem-cancel-head-np ax-add-cong
  lem-eq-trans lem-eq-trans ax-add-cong lem-eq-trans f-a f-b f-u f-v
  syn-mul syn-mul syn-mul syn-neg f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u
  f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-a f-b f-u f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add lem-add-left-comm f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul
  f-a f-b f-u f-v syn-mul syn-mul syn-mul syn-neg f-a f-b f-u f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-b f-b
  f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul ax-eq-refl f-a
  f-b f-u f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  lem-cancel-head-np ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans f-u syn-sq f-v syn-sq syn-add f-a syn-sq f-b
  syn-sq syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a
  f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add
  syn-add f-u syn-sq f-v syn-sq syn-add f-a syn-sq f-b syn-sq syn-add
  syn-mul f-u f-u syn-mul f-v f-v syn-mul syn-add f-a f-a syn-mul f-b
  f-b syn-mul syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add
  syn-add syn-add f-u syn-sq f-v syn-sq syn-add f-u f-u syn-mul f-v f-v
  syn-mul syn-add f-a syn-sq f-b syn-sq syn-add f-a f-a syn-mul f-b f-b
  syn-mul syn-add f-u syn-sq f-v syn-sq syn-add f-u f-u syn-mul f-v f-v
  syn-mul syn-add f-u f-u syn-mul f-v f-v syn-mul syn-add f-u syn-sq f-u
  f-u syn-mul f-v syn-sq f-v f-v syn-mul f-u syn-sq f-u f-u syn-mul f-u
  f-u syn-mul f-u syn-sq f-u f-u syn-mul f-u f-u syn-mul f-u df-sq f-u
  f-u f-u f-u f-u ax-eq-refl f-u ax-eq-refl ax-mul-cong lem-eq-trans f-u
  f-u syn-mul ax-eq-refl lem-eq-trans f-v syn-sq f-v f-v syn-mul f-v f-v
  syn-mul f-v syn-sq f-v f-v syn-mul f-v f-v syn-mul f-v df-sq f-v f-v
  f-v f-v f-v ax-eq-refl f-v ax-eq-refl ax-mul-cong lem-eq-trans f-v f-v
  syn-mul ax-eq-refl lem-eq-trans ax-add-cong f-u f-u syn-mul f-v f-v
  syn-mul syn-add ax-eq-refl lem-eq-trans f-a syn-sq f-b syn-sq syn-add
  f-a f-a syn-mul f-b f-b syn-mul syn-add f-a f-a syn-mul f-b f-b
  syn-mul syn-add f-a syn-sq f-a f-a syn-mul f-b syn-sq f-b f-b syn-mul
  f-a syn-sq f-a f-a syn-mul f-a f-a syn-mul f-a syn-sq f-a f-a syn-mul
  f-a f-a syn-mul f-a df-sq f-a f-a f-a f-a f-a ax-eq-refl f-a
  ax-eq-refl ax-mul-cong lem-eq-trans f-a f-a syn-mul ax-eq-refl
  lem-eq-trans f-b syn-sq f-b f-b syn-mul f-b f-b syn-mul f-b syn-sq f-b
  f-b syn-mul f-b f-b syn-mul f-b df-sq f-b f-b f-b f-b f-b ax-eq-refl
  f-b ax-eq-refl ax-mul-cong lem-eq-trans f-b f-b syn-mul ax-eq-refl
  lem-eq-trans ax-add-cong f-a f-a syn-mul f-b f-b syn-mul syn-add
  ax-eq-refl lem-eq-trans ax-mul-cong f-u f-u syn-mul f-v f-v syn-mul
  syn-add f-a f-a syn-mul f-b f-b syn-mul syn-add syn-mul f-a f-a f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-u f-u syn-mul
  syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add syn-add f-u f-u syn-mul f-v f-v syn-mul syn-add f-a
  f-a syn-mul f-b f-b syn-mul syn-add syn-mul f-u f-u syn-mul f-a f-a
  syn-mul f-b f-b syn-mul syn-add syn-mul f-v f-v syn-mul f-a f-a
  syn-mul f-b f-b syn-mul syn-add syn-mul syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add f-u f-u syn-mul f-v f-v
  syn-mul f-a f-a syn-mul f-b f-b syn-mul syn-add lem-distrib-r f-u f-u
  syn-mul f-a f-a syn-mul f-b f-b syn-mul syn-add syn-mul f-a f-a f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-v f-v syn-mul f-a f-a syn-mul f-b f-b syn-mul syn-add
  syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add f-u f-u syn-mul f-a f-a syn-mul f-b
  f-b syn-mul syn-add syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul
  syn-add f-u f-u syn-mul f-a f-a syn-mul f-b f-b syn-mul syn-add
  syn-mul f-u f-u syn-mul f-a f-a syn-mul syn-mul f-u f-u syn-mul f-b
  f-b syn-mul syn-mul syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add f-u f-u syn-mul f-a
  f-a syn-mul f-b f-b syn-mul ax-distrib f-u f-u syn-mul f-a f-a syn-mul
  syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-u f-u syn-mul f-b
  f-b syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-u f-u
  syn-mul f-a f-a syn-mul syn-mul f-u f-a f-a f-u syn-mul syn-mul
  syn-mul f-a f-a f-u f-u syn-mul syn-mul syn-mul f-u f-u syn-mul f-a
  f-a syn-mul syn-mul f-u f-u f-a f-a syn-mul syn-mul syn-mul f-u f-a
  f-a f-u syn-mul syn-mul syn-mul f-u f-u f-a f-a syn-mul ax-mul-assoc
  f-u f-u f-u f-a f-a syn-mul syn-mul f-a f-a f-u syn-mul syn-mul f-u
  ax-eq-refl f-u f-a f-a syn-mul syn-mul f-a f-u f-a syn-mul syn-mul f-a
  f-a f-u syn-mul syn-mul f-u f-a f-a lem-mul-left-comm f-a f-a f-u f-a
  syn-mul f-a f-u syn-mul f-a ax-eq-refl f-u f-a ax-mul-comm ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans f-u f-a f-a f-u syn-mul syn-mul
  syn-mul f-a f-u f-a f-u syn-mul syn-mul syn-mul f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-u f-a f-a f-u syn-mul lem-mul-left-comm f-a
  f-a f-u f-a f-u syn-mul syn-mul f-a f-u f-u syn-mul syn-mul f-a
  ax-eq-refl f-u f-a f-u syn-mul syn-mul f-a f-u f-u syn-mul syn-mul f-a
  f-u f-u syn-mul syn-mul f-u f-a f-u lem-mul-left-comm f-a f-a f-u f-u
  syn-mul f-u f-u syn-mul f-a ax-eq-refl f-u f-u syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans lem-eq-trans f-u f-u
  syn-mul f-b f-b syn-mul syn-mul f-u f-b f-b f-u syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-u f-u syn-mul f-b
  f-b syn-mul syn-mul f-u f-u f-b f-b syn-mul syn-mul syn-mul f-u f-b
  f-b f-u syn-mul syn-mul syn-mul f-u f-u f-b f-b syn-mul ax-mul-assoc
  f-u f-u f-u f-b f-b syn-mul syn-mul f-b f-b f-u syn-mul syn-mul f-u
  ax-eq-refl f-u f-b f-b syn-mul syn-mul f-b f-u f-b syn-mul syn-mul f-b
  f-b f-u syn-mul syn-mul f-u f-b f-b lem-mul-left-comm f-b f-b f-u f-b
  syn-mul f-b f-u syn-mul f-b ax-eq-refl f-u f-b ax-mul-comm ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans f-u f-b f-b f-u syn-mul syn-mul
  syn-mul f-b f-u f-b f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul f-u f-b f-b f-u syn-mul lem-mul-left-comm f-b
  f-b f-u f-b f-u syn-mul syn-mul f-b f-u f-u syn-mul syn-mul f-b
  ax-eq-refl f-u f-b f-u syn-mul syn-mul f-b f-u f-u syn-mul syn-mul f-b
  f-u f-u syn-mul syn-mul f-u f-b f-u lem-mul-left-comm f-b f-b f-u f-u
  syn-mul f-u f-u syn-mul f-b ax-eq-refl f-u f-u syn-mul ax-eq-refl
  ax-mul-cong lem-eq-trans ax-mul-cong lem-eq-trans lem-eq-trans
  ax-add-cong lem-eq-trans f-a f-a f-u f-u syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans
  f-v f-v syn-mul f-a f-a syn-mul f-b f-b syn-mul syn-add syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add f-v f-v syn-mul f-a f-a syn-mul
  f-b f-b syn-mul syn-add syn-mul f-v f-v syn-mul f-a f-a syn-mul
  syn-mul f-v f-v syn-mul f-b f-b syn-mul syn-mul syn-add f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add f-v f-v syn-mul f-a f-a syn-mul f-b f-b syn-mul ax-distrib f-v
  f-v syn-mul f-a f-a syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-v f-v syn-mul f-b f-b syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul f-v f-v syn-mul f-a f-a syn-mul syn-mul f-v
  f-a f-a f-v syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-v f-v syn-mul f-a f-a syn-mul syn-mul f-v f-v f-a f-a
  syn-mul syn-mul syn-mul f-v f-a f-a f-v syn-mul syn-mul syn-mul f-v
  f-v f-a f-a syn-mul ax-mul-assoc f-v f-v f-v f-a f-a syn-mul syn-mul
  f-a f-a f-v syn-mul syn-mul f-v ax-eq-refl f-v f-a f-a syn-mul syn-mul
  f-a f-v f-a syn-mul syn-mul f-a f-a f-v syn-mul syn-mul f-v f-a f-a
  lem-mul-left-comm f-a f-a f-v f-a syn-mul f-a f-v syn-mul f-a
  ax-eq-refl f-v f-a ax-mul-comm ax-mul-cong lem-eq-trans ax-mul-cong
  lem-eq-trans f-v f-a f-a f-v syn-mul syn-mul syn-mul f-a f-v f-a f-v
  syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-v
  f-a f-a f-v syn-mul lem-mul-left-comm f-a f-a f-v f-a f-v syn-mul
  syn-mul f-a f-v f-v syn-mul syn-mul f-a ax-eq-refl f-v f-a f-v syn-mul
  syn-mul f-a f-v f-v syn-mul syn-mul f-a f-v f-v syn-mul syn-mul f-v
  f-a f-v lem-mul-left-comm f-a f-a f-v f-v syn-mul f-v f-v syn-mul f-a
  ax-eq-refl f-v f-v syn-mul ax-eq-refl ax-mul-cong lem-eq-trans
  ax-mul-cong lem-eq-trans lem-eq-trans f-v f-v syn-mul f-b f-b syn-mul
  syn-mul f-v f-b f-b f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul f-v f-v syn-mul f-b f-b syn-mul syn-mul f-v
  f-v f-b f-b syn-mul syn-mul syn-mul f-v f-b f-b f-v syn-mul syn-mul
  syn-mul f-v f-v f-b f-b syn-mul ax-mul-assoc f-v f-v f-v f-b f-b
  syn-mul syn-mul f-b f-b f-v syn-mul syn-mul f-v ax-eq-refl f-v f-b f-b
  syn-mul syn-mul f-b f-v f-b syn-mul syn-mul f-b f-b f-v syn-mul
  syn-mul f-v f-b f-b lem-mul-left-comm f-b f-b f-v f-b syn-mul f-b f-v
  syn-mul f-b ax-eq-refl f-v f-b ax-mul-comm ax-mul-cong lem-eq-trans
  ax-mul-cong lem-eq-trans f-v f-b f-b f-v syn-mul syn-mul syn-mul f-b
  f-v f-b f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul f-v f-b f-b f-v syn-mul lem-mul-left-comm f-b f-b f-v f-b f-v
  syn-mul syn-mul f-b f-v f-v syn-mul syn-mul f-b ax-eq-refl f-v f-b f-v
  syn-mul syn-mul f-b f-v f-v syn-mul syn-mul f-b f-v f-v syn-mul
  syn-mul f-v f-b f-v lem-mul-left-comm f-b f-b f-v f-v syn-mul f-v f-v
  syn-mul f-b ax-eq-refl f-v f-v syn-mul ax-eq-refl ax-mul-cong
  lem-eq-trans ax-mul-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add ax-eq-refl lem-eq-trans ax-add-cong
  lem-eq-trans f-a f-a f-u f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u
  syn-mul syn-mul syn-mul syn-add f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add f-a
  f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul syn-add f-a f-a f-v
  f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add syn-add f-a f-a f-u f-u syn-mul syn-mul syn-mul f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul
  f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a
  f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul
  syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v
  syn-mul syn-mul syn-mul syn-add syn-add syn-add f-a f-a f-u f-u
  syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add ax-add-assoc f-a f-a f-u f-u syn-mul syn-mul syn-mul
  f-a f-a f-u f-u syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul
  syn-mul syn-mul f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add f-a f-a f-u f-u syn-mul
  syn-mul syn-mul ax-eq-refl f-b f-b f-u f-u syn-mul syn-mul syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul f-b
  f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul syn-add syn-add f-b f-b f-u f-u syn-mul syn-mul syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul
  syn-mul lem-add-left-comm f-a f-a f-v f-v syn-mul syn-mul syn-mul f-a
  f-a f-v f-v syn-mul syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul
  syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul syn-add f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add f-a f-a f-v f-v syn-mul syn-mul syn-mul ax-eq-refl f-b f-b f-u
  f-u syn-mul syn-mul syn-mul f-b f-b f-v f-v syn-mul syn-mul syn-mul
  syn-add ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  f-a f-a f-u f-u syn-mul syn-mul syn-mul f-a f-a f-v f-v syn-mul
  syn-mul syn-mul f-b f-b f-u f-u syn-mul syn-mul syn-mul f-b f-b f-v
  f-v syn-mul syn-mul syn-mul syn-add syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans $.

$( RoCAOS Theorem 4 (Circular F_83[i] Unit-Norm Preservation): whenever `a^2 + b^2 = 1`, $)
$( multiplying `(u + i*v)` by unit rotor `(a + i*b)` preserves norm `(u*a - v*b)^2 + (u*b + v*a)^2 = u^2 + v^2`. $)
${
  thm-f83i-brahmagupta-norm.1 $e |- ( ( sq ( a ) + sq ( b ) ) = 1 ) $.
  thm-f83i-brahmagupta-norm $p |- ( ( sq ( ( ( u * a ) - ( v * b ) ) ) + sq ( ( ( u * b ) + ( v * a ) ) ) ) = ( sq ( u ) + sq ( v ) ) ) $=
    f-u f-a syn-mul f-v f-b syn-mul syn-sub syn-sq f-u f-b syn-mul f-v f-a
    syn-mul syn-add syn-sq syn-add f-u syn-sq f-v syn-sq syn-add syn-1
    syn-mul f-u syn-sq f-v syn-sq syn-add f-u f-a syn-mul f-v f-b syn-mul
    syn-sub syn-sq f-u f-b syn-mul f-v f-a syn-mul syn-add syn-sq syn-add
    f-u syn-sq f-v syn-sq syn-add f-a syn-sq f-b syn-sq syn-add syn-mul
    f-u syn-sq f-v syn-sq syn-add syn-1 syn-mul f-a f-b f-u f-v
    thm-brahmagupta-fibonacci f-u syn-sq f-v syn-sq syn-add f-u syn-sq f-v
    syn-sq syn-add f-a syn-sq f-b syn-sq syn-add syn-1 f-u syn-sq f-v
    syn-sq syn-add ax-eq-refl thm-f83i-brahmagupta-norm.1 ax-mul-cong
    lem-eq-trans f-u syn-sq f-v syn-sq syn-add ax-mul-one lem-eq-trans $.
$}

$( --- 9. Family 5: Two-Gear Liquid->Sealed Net-Diff Telescoping ---        $)
$( Derived zero preservation `pi(0s) = 0` from additive homomorphism `ax-pi-add`. $)
lem-pi-zero $p |- ( pi ( 0s ) = 0 ) $=
  syn-s0 syn-pi syn-s0 syn-pi syn-0 syn-s0 syn-pi syn-s0 syn-pi syn-add
  syn-s0 syn-pi syn-0 syn-s0 syn-pi syn-add syn-s0 syn-pi syn-s0 syn-pi
  syn-add syn-s0 syn-s0 syn-sadd syn-pi syn-s0 syn-pi syn-s0 syn-s0
  syn-sadd syn-pi syn-s0 syn-pi syn-s0 syn-pi syn-add syn-s0 syn-s0
  ax-pi-add lem-eq-sym syn-s0 syn-s0 syn-sadd syn-s0 syn-s0 ax-sadd-zero
  ax-pi-cong lem-eq-trans syn-0 syn-s0 syn-pi syn-add syn-s0 syn-pi
  syn-s0 syn-pi lem-zero-add lem-eq-sym lem-eq-trans lem-add-cancel-r $.

$( Derived negation commutation `pi(negS s1) = - pi(s1)`.                   $)
lem-pi-neg $p |- ( pi ( ( negS s1 ) ) = ( - pi ( s1 ) ) ) $=
  f-s1 syn-sneg syn-pi f-s1 syn-pi f-s1 syn-sneg syn-pi f-s1 syn-pi
  syn-add syn-s0 syn-pi syn-0 f-s1 syn-sneg syn-pi f-s1 syn-pi syn-add
  f-s1 f-s1 syn-sneg syn-sadd syn-pi syn-s0 syn-pi f-s1 syn-sneg syn-pi
  f-s1 syn-pi syn-add f-s1 syn-pi f-s1 syn-sneg syn-pi syn-add f-s1 f-s1
  syn-sneg syn-sadd syn-pi f-s1 syn-sneg syn-pi f-s1 syn-pi ax-add-comm
  f-s1 f-s1 syn-sneg syn-sadd syn-pi f-s1 syn-pi f-s1 syn-sneg syn-pi
  syn-add f-s1 f-s1 syn-sneg ax-pi-add lem-eq-sym lem-eq-trans f-s1 f-s1
  syn-sneg syn-sadd syn-s0 f-s1 ax-sadd-neg ax-pi-cong lem-eq-trans
  lem-pi-zero lem-eq-trans lem-neg-unique $.

$( Prefix projection `pi: R^1024 -> R^16` commutes with vector subtraction `pi(s1 -s s2) = pi(s1) - pi(s2)`. $)
thm-pi-sub-hom $p |- ( pi ( ( s1 -s s2 ) ) = ( pi ( s1 ) - pi ( s2 ) ) ) $=
  f-s1 f-s2 syn-ssub syn-pi f-s1 syn-pi f-s2 syn-pi syn-neg syn-add f-s1
  syn-pi f-s2 syn-pi syn-sub f-s1 f-s2 syn-ssub syn-pi f-s1 syn-pi f-s2
  syn-sneg syn-pi syn-add f-s1 syn-pi f-s2 syn-pi syn-neg syn-add f-s1
  f-s2 syn-ssub syn-pi f-s1 f-s2 syn-sneg syn-sadd syn-pi f-s1 syn-pi
  f-s2 syn-sneg syn-pi syn-add f-s1 f-s2 syn-ssub f-s1 f-s2 syn-sneg
  syn-sadd f-s1 f-s2 df-ssub ax-pi-cong f-s1 f-s2 syn-sneg ax-pi-add
  lem-eq-trans f-s1 syn-pi f-s1 syn-pi f-s2 syn-sneg syn-pi f-s2 syn-pi
  syn-neg f-s1 syn-pi ax-eq-refl f-s2 lem-pi-neg ax-add-cong
  lem-eq-trans f-s1 syn-pi f-s2 syn-pi syn-sub f-s1 syn-pi f-s2 syn-pi
  syn-neg syn-add f-s1 syn-pi f-s2 syn-pi df-sub lem-eq-sym lem-eq-trans $.

$( Explicit product witness `R^1024 = R^16 x R^1008`: `pfst(<L1,T1> -p <L2,T2>) = pfst(<L1,T1>) - pfst(<L2,T2>)`. $)
lem-pfst-sub-hom $p |- ( pfst ( ( < a , b > -p < c , d > ) ) = ( pfst ( < a , b > ) - pfst ( < c , d > ) ) ) $=
  f-a f-b syn-pair f-c f-d syn-pair syn-psub syn-pfst f-a f-c syn-sub
  f-a f-b syn-pair syn-pfst f-c f-d syn-pair syn-pfst syn-sub f-a f-b
  syn-pair f-c f-d syn-pair syn-psub syn-pfst f-a f-c syn-sub f-b f-d
  syn-sub syn-pair syn-pfst f-a f-c syn-sub f-a f-b syn-pair f-c f-d
  syn-pair syn-psub f-a f-c syn-sub f-b f-d syn-sub syn-pair f-a f-b f-c
  f-d df-psub ax-pfst-cong f-a f-c syn-sub f-b f-d syn-sub df-pfst
  lem-eq-trans f-a f-a f-b syn-pair syn-pfst f-c f-c f-d syn-pair
  syn-pfst f-a f-b syn-pair syn-pfst f-a f-a f-b df-pfst lem-eq-sym f-c
  f-d syn-pair syn-pfst f-c f-c f-d df-pfst lem-eq-sym lem-sub-cong
  lem-eq-trans $.

$( RoCAOS Theorem 5a (Two-Gear Liquid->Sealed Net-Diff Conservation): under `pi(s0) = l0`, $)
$( updating `Solid_1024` once on net surviving diff `s0 +s (x3 -s x0)` preserves $)
$( `pi(Solid_1024) = Liquid_16` across intermediate session edits `x0 -> x1 -> x2 -> x3`. $)
${
  thm-twogear-prefix-telescoping.1 $e |- ( pi ( s0 ) = l0 ) $.
  thm-twogear-prefix-telescoping $p |- ( pi ( ( s0 +s ( x3 -s x0 ) ) ) = ( ( ( l0 + ( pi ( x1 ) - pi ( x0 ) ) ) + ( pi ( x2 ) - pi ( x1 ) ) ) + ( pi ( x3 ) - pi ( x2 ) ) ) ) $=
    f-s0 f-x3 f-x0 syn-ssub syn-sadd syn-pi f-l0 f-x3 syn-pi f-x0 syn-pi
    syn-sub syn-add f-l0 f-x1 syn-pi f-x0 syn-pi syn-sub syn-add f-x2
    syn-pi f-x1 syn-pi syn-sub syn-add f-x3 syn-pi f-x2 syn-pi syn-sub
    syn-add f-s0 f-x3 f-x0 syn-ssub syn-sadd syn-pi f-s0 syn-pi f-x3 f-x0
    syn-ssub syn-pi syn-add f-l0 f-x3 syn-pi f-x0 syn-pi syn-sub syn-add
    f-s0 f-x3 f-x0 syn-ssub ax-pi-add f-s0 syn-pi f-l0 f-x3 f-x0 syn-ssub
    syn-pi f-x3 syn-pi f-x0 syn-pi syn-sub
    thm-twogear-prefix-telescoping.1 f-x3 f-x0 thm-pi-sub-hom ax-add-cong
    lem-eq-trans f-l0 f-x3 syn-pi f-x0 syn-pi syn-sub syn-add f-l0 f-x0
    syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-x1 syn-pi f-x0
    syn-pi syn-sub syn-add f-x2 syn-pi f-x1 syn-pi syn-sub syn-add f-x3
    syn-pi f-x2 syn-pi syn-sub syn-add f-l0 f-x3 syn-pi f-x0 syn-pi
    syn-sub syn-add f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add syn-add
    f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-l0 f-x3
    syn-pi f-x0 syn-pi syn-sub f-x0 syn-pi syn-neg f-x3 syn-pi syn-add
    f-l0 ax-eq-refl f-x3 syn-pi f-x0 syn-pi syn-sub f-x3 syn-pi f-x0
    syn-pi syn-neg syn-add f-x0 syn-pi syn-neg f-x3 syn-pi syn-add f-x3
    syn-pi f-x0 syn-pi syn-sub f-x3 syn-pi f-x0 syn-pi syn-neg syn-add
    f-x3 syn-pi f-x0 syn-pi syn-neg syn-add f-x3 syn-pi f-x0 syn-pi df-sub
    f-x3 syn-pi f-x3 syn-pi f-x0 syn-pi syn-neg f-x0 syn-pi syn-neg f-x3
    syn-pi ax-eq-refl f-x0 syn-pi syn-neg f-x0 syn-pi syn-neg f-x0 syn-pi
    syn-neg f-x0 syn-pi f-x0 syn-pi f-x0 syn-pi ax-eq-refl ax-neg-cong
    f-x0 syn-pi syn-neg ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans
    f-x3 syn-pi f-x0 syn-pi syn-neg ax-add-comm lem-eq-trans ax-add-cong
    f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add syn-add ax-eq-refl
    lem-eq-trans f-l0 f-x1 syn-pi f-x0 syn-pi syn-sub syn-add f-x2 syn-pi
    f-x1 syn-pi syn-sub syn-add f-x3 syn-pi f-x2 syn-pi syn-sub syn-add
    f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-x1 syn-pi
    f-x0 syn-pi syn-sub syn-add f-x2 syn-pi f-x1 syn-pi syn-sub syn-add
    f-x3 syn-pi f-x2 syn-pi syn-sub syn-add f-l0 f-x0 syn-pi syn-neg f-x2
    syn-pi syn-add syn-add f-x2 syn-pi syn-neg f-x3 syn-pi syn-add syn-add
    f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-x1 syn-pi
    f-x0 syn-pi syn-sub syn-add f-x2 syn-pi f-x1 syn-pi syn-sub syn-add
    f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-x3 syn-pi f-x2
    syn-pi syn-sub f-x2 syn-pi syn-neg f-x3 syn-pi syn-add f-l0 f-x1
    syn-pi f-x0 syn-pi syn-sub syn-add f-x2 syn-pi f-x1 syn-pi syn-sub
    syn-add f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi syn-add syn-add f-x1
    syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg
    f-x2 syn-pi syn-add syn-add f-l0 f-x1 syn-pi f-x0 syn-pi syn-sub
    syn-add f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi syn-add syn-add f-x2
    syn-pi f-x1 syn-pi syn-sub f-x1 syn-pi syn-neg f-x2 syn-pi syn-add
    f-l0 f-x1 syn-pi f-x0 syn-pi syn-sub syn-add f-l0 f-x0 syn-pi syn-neg
    f-x1 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi
    syn-add syn-add f-l0 f-l0 f-x1 syn-pi f-x0 syn-pi syn-sub f-x0 syn-pi
    syn-neg f-x1 syn-pi syn-add f-l0 ax-eq-refl f-x1 syn-pi f-x0 syn-pi
    syn-sub f-x1 syn-pi f-x0 syn-pi syn-neg syn-add f-x0 syn-pi syn-neg
    f-x1 syn-pi syn-add f-x1 syn-pi f-x0 syn-pi syn-sub f-x1 syn-pi f-x0
    syn-pi syn-neg syn-add f-x1 syn-pi f-x0 syn-pi syn-neg syn-add f-x1
    syn-pi f-x0 syn-pi df-sub f-x1 syn-pi f-x1 syn-pi f-x0 syn-pi syn-neg
    f-x0 syn-pi syn-neg f-x1 syn-pi ax-eq-refl f-x0 syn-pi syn-neg f-x0
    syn-pi syn-neg f-x0 syn-pi syn-neg f-x0 syn-pi f-x0 syn-pi f-x0 syn-pi
    ax-eq-refl ax-neg-cong f-x0 syn-pi syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-x1 syn-pi f-x0 syn-pi syn-neg ax-add-comm
    lem-eq-trans ax-add-cong f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi syn-add
    syn-add ax-eq-refl lem-eq-trans f-x2 syn-pi f-x1 syn-pi syn-sub f-x2
    syn-pi f-x1 syn-pi syn-neg syn-add f-x1 syn-pi syn-neg f-x2 syn-pi
    syn-add f-x2 syn-pi f-x1 syn-pi syn-sub f-x2 syn-pi f-x1 syn-pi
    syn-neg syn-add f-x2 syn-pi f-x1 syn-pi syn-neg syn-add f-x2 syn-pi
    f-x1 syn-pi df-sub f-x2 syn-pi f-x2 syn-pi f-x1 syn-pi syn-neg f-x1
    syn-pi syn-neg f-x2 syn-pi ax-eq-refl f-x1 syn-pi syn-neg f-x1 syn-pi
    syn-neg f-x1 syn-pi syn-neg f-x1 syn-pi f-x1 syn-pi f-x1 syn-pi
    ax-eq-refl ax-neg-cong f-x1 syn-pi syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-x2 syn-pi f-x1 syn-pi syn-neg ax-add-comm
    lem-eq-trans ax-add-cong f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi syn-add
    syn-add f-x1 syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-l0 f-x0
    syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg
    f-x2 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi
    syn-add syn-add f-x1 syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-l0
    f-x0 syn-pi syn-neg f-x1 syn-pi syn-add f-x1 syn-pi syn-neg f-x2
    syn-pi syn-add syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi
    syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x1 syn-pi syn-add f-x1
    syn-pi syn-neg f-x2 syn-pi syn-add ax-add-assoc f-l0 f-l0 f-x0 syn-pi
    syn-neg f-x1 syn-pi syn-add f-x1 syn-pi syn-neg f-x2 syn-pi syn-add
    syn-add f-x0 syn-pi syn-neg f-x2 syn-pi syn-add f-l0 ax-eq-refl f-x0
    syn-pi syn-neg f-x1 syn-pi syn-add f-x1 syn-pi syn-neg f-x2 syn-pi
    syn-add syn-add f-x0 syn-pi syn-neg f-x2 syn-pi syn-add f-x0 syn-pi
    syn-neg f-x2 syn-pi syn-add f-x0 syn-pi syn-neg f-x1 syn-pi syn-add
    f-x1 syn-pi syn-neg f-x2 syn-pi syn-add syn-add f-x0 syn-pi syn-neg
    f-x1 syn-pi f-x1 syn-pi syn-neg f-x2 syn-pi syn-add syn-add syn-add
    f-x0 syn-pi syn-neg f-x2 syn-pi syn-add f-x0 syn-pi syn-neg f-x1
    syn-pi f-x1 syn-pi syn-neg f-x2 syn-pi syn-add ax-add-assoc f-x0
    syn-pi syn-neg f-x0 syn-pi syn-neg f-x1 syn-pi f-x1 syn-pi syn-neg
    f-x2 syn-pi syn-add syn-add f-x2 syn-pi f-x0 syn-pi syn-neg ax-eq-refl
    f-x1 syn-pi f-x2 syn-pi lem-cancel-head-pn ax-add-cong lem-eq-trans
    f-x0 syn-pi syn-neg f-x2 syn-pi syn-add ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi syn-add
    syn-add ax-eq-refl lem-eq-trans lem-eq-trans f-x3 syn-pi f-x2 syn-pi
    syn-sub f-x3 syn-pi f-x2 syn-pi syn-neg syn-add f-x2 syn-pi syn-neg
    f-x3 syn-pi syn-add f-x3 syn-pi f-x2 syn-pi syn-sub f-x3 syn-pi f-x2
    syn-pi syn-neg syn-add f-x3 syn-pi f-x2 syn-pi syn-neg syn-add f-x3
    syn-pi f-x2 syn-pi df-sub f-x3 syn-pi f-x3 syn-pi f-x2 syn-pi syn-neg
    f-x2 syn-pi syn-neg f-x3 syn-pi ax-eq-refl f-x2 syn-pi syn-neg f-x2
    syn-pi syn-neg f-x2 syn-pi syn-neg f-x2 syn-pi f-x2 syn-pi f-x2 syn-pi
    ax-eq-refl ax-neg-cong f-x2 syn-pi syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-x3 syn-pi f-x2 syn-pi syn-neg ax-add-comm
    lem-eq-trans ax-add-cong f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi syn-add
    syn-add f-x2 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-x0
    syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg
    f-x3 syn-pi syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi
    syn-add syn-add f-x2 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-l0
    f-x0 syn-pi syn-neg f-x2 syn-pi syn-add f-x2 syn-pi syn-neg f-x3
    syn-pi syn-add syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi
    syn-add syn-add f-l0 f-x0 syn-pi syn-neg f-x2 syn-pi syn-add f-x2
    syn-pi syn-neg f-x3 syn-pi syn-add ax-add-assoc f-l0 f-l0 f-x0 syn-pi
    syn-neg f-x2 syn-pi syn-add f-x2 syn-pi syn-neg f-x3 syn-pi syn-add
    syn-add f-x0 syn-pi syn-neg f-x3 syn-pi syn-add f-l0 ax-eq-refl f-x0
    syn-pi syn-neg f-x2 syn-pi syn-add f-x2 syn-pi syn-neg f-x3 syn-pi
    syn-add syn-add f-x0 syn-pi syn-neg f-x3 syn-pi syn-add f-x0 syn-pi
    syn-neg f-x3 syn-pi syn-add f-x0 syn-pi syn-neg f-x2 syn-pi syn-add
    f-x2 syn-pi syn-neg f-x3 syn-pi syn-add syn-add f-x0 syn-pi syn-neg
    f-x2 syn-pi f-x2 syn-pi syn-neg f-x3 syn-pi syn-add syn-add syn-add
    f-x0 syn-pi syn-neg f-x3 syn-pi syn-add f-x0 syn-pi syn-neg f-x2
    syn-pi f-x2 syn-pi syn-neg f-x3 syn-pi syn-add ax-add-assoc f-x0
    syn-pi syn-neg f-x0 syn-pi syn-neg f-x2 syn-pi f-x2 syn-pi syn-neg
    f-x3 syn-pi syn-add syn-add f-x3 syn-pi f-x0 syn-pi syn-neg ax-eq-refl
    f-x2 syn-pi f-x3 syn-pi lem-cancel-head-pn ax-add-cong lem-eq-trans
    f-x0 syn-pi syn-neg f-x3 syn-pi syn-add ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-l0 f-x0 syn-pi syn-neg f-x3 syn-pi syn-add
    syn-add ax-eq-refl lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans
    lem-eq-trans $.
$}

$( RoCAOS Theorem 5b (Arbitrary-Length Session Inductive Step): if `pi(s0 +s (xm -s x0)) = lm` $)
$( after `m` hot-path writes, then after write `m + 1` (`xm -> xn`) net-diff sealing satisfies $)
$( `pi(s0 +s (xn -s x0)) = lm + (pi(xn) - pi(xm))`.                         $)
${
  thm-twogear-inductive-step.1 $e |- ( pi ( ( s0 +s ( xm -s x0 ) ) ) = lm ) $.
  thm-twogear-inductive-step $p |- ( pi ( ( s0 +s ( xn -s x0 ) ) ) = ( lm + ( pi ( xn ) - pi ( xm ) ) ) ) $=
    f-s0 f-xn f-x0 syn-ssub syn-sadd syn-pi f-s0 syn-pi f-xm syn-pi f-x0
    syn-pi syn-sub syn-add f-xn syn-pi f-xm syn-pi syn-sub syn-add f-lm
    f-xn syn-pi f-xm syn-pi syn-sub syn-add f-s0 f-xn f-x0 syn-ssub
    syn-sadd syn-pi f-s0 syn-pi f-xn syn-pi f-x0 syn-pi syn-sub syn-add
    f-s0 syn-pi f-xm syn-pi f-x0 syn-pi syn-sub syn-add f-xn syn-pi f-xm
    syn-pi syn-sub syn-add f-s0 f-xn f-x0 syn-ssub syn-sadd syn-pi f-s0
    syn-pi f-xn f-x0 syn-ssub syn-pi syn-add f-s0 syn-pi f-xn syn-pi f-x0
    syn-pi syn-sub syn-add f-s0 f-xn f-x0 syn-ssub ax-pi-add f-s0 syn-pi
    f-s0 syn-pi f-xn f-x0 syn-ssub syn-pi f-xn syn-pi f-x0 syn-pi syn-sub
    f-s0 syn-pi ax-eq-refl f-xn f-x0 thm-pi-sub-hom ax-add-cong
    lem-eq-trans f-s0 syn-pi f-xn syn-pi f-x0 syn-pi syn-sub syn-add f-s0
    syn-pi f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi
    f-xm syn-pi f-x0 syn-pi syn-sub syn-add f-xn syn-pi f-xm syn-pi
    syn-sub syn-add f-s0 syn-pi f-xn syn-pi f-x0 syn-pi syn-sub syn-add
    f-s0 syn-pi f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0
    syn-pi f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi
    f-s0 syn-pi f-xn syn-pi f-x0 syn-pi syn-sub f-x0 syn-pi syn-neg f-xn
    syn-pi syn-add f-s0 syn-pi ax-eq-refl f-xn syn-pi f-x0 syn-pi syn-sub
    f-xn syn-pi f-x0 syn-pi syn-neg syn-add f-x0 syn-pi syn-neg f-xn
    syn-pi syn-add f-xn syn-pi f-x0 syn-pi syn-sub f-xn syn-pi f-x0 syn-pi
    syn-neg syn-add f-xn syn-pi f-x0 syn-pi syn-neg syn-add f-xn syn-pi
    f-x0 syn-pi df-sub f-xn syn-pi f-xn syn-pi f-x0 syn-pi syn-neg f-x0
    syn-pi syn-neg f-xn syn-pi ax-eq-refl f-x0 syn-pi syn-neg f-x0 syn-pi
    syn-neg f-x0 syn-pi syn-neg f-x0 syn-pi f-x0 syn-pi f-x0 syn-pi
    ax-eq-refl ax-neg-cong f-x0 syn-pi syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-xn syn-pi f-x0 syn-pi syn-neg ax-add-comm
    lem-eq-trans ax-add-cong f-s0 syn-pi f-x0 syn-pi syn-neg f-xn syn-pi
    syn-add syn-add ax-eq-refl lem-eq-trans f-s0 syn-pi f-xm syn-pi f-x0
    syn-pi syn-sub syn-add f-xn syn-pi f-xm syn-pi syn-sub syn-add f-s0
    syn-pi f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi
    f-xm syn-pi f-x0 syn-pi syn-sub syn-add f-xn syn-pi f-xm syn-pi
    syn-sub syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi syn-add
    syn-add f-xm syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi
    f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi f-xm
    syn-pi f-x0 syn-pi syn-sub syn-add f-s0 syn-pi f-x0 syn-pi syn-neg
    f-xm syn-pi syn-add syn-add f-xn syn-pi f-xm syn-pi syn-sub f-xm
    syn-pi syn-neg f-xn syn-pi syn-add f-s0 syn-pi f-xm syn-pi f-x0 syn-pi
    syn-sub syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi syn-add
    syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi syn-add syn-add
    f-s0 syn-pi f-s0 syn-pi f-xm syn-pi f-x0 syn-pi syn-sub f-x0 syn-pi
    syn-neg f-xm syn-pi syn-add f-s0 syn-pi ax-eq-refl f-xm syn-pi f-x0
    syn-pi syn-sub f-xm syn-pi f-x0 syn-pi syn-neg syn-add f-x0 syn-pi
    syn-neg f-xm syn-pi syn-add f-xm syn-pi f-x0 syn-pi syn-sub f-xm
    syn-pi f-x0 syn-pi syn-neg syn-add f-xm syn-pi f-x0 syn-pi syn-neg
    syn-add f-xm syn-pi f-x0 syn-pi df-sub f-xm syn-pi f-xm syn-pi f-x0
    syn-pi syn-neg f-x0 syn-pi syn-neg f-xm syn-pi ax-eq-refl f-x0 syn-pi
    syn-neg f-x0 syn-pi syn-neg f-x0 syn-pi syn-neg f-x0 syn-pi f-x0
    syn-pi f-x0 syn-pi ax-eq-refl ax-neg-cong f-x0 syn-pi syn-neg
    ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-xm syn-pi f-x0
    syn-pi syn-neg ax-add-comm lem-eq-trans ax-add-cong f-s0 syn-pi f-x0
    syn-pi syn-neg f-xm syn-pi syn-add syn-add ax-eq-refl lem-eq-trans
    f-xn syn-pi f-xm syn-pi syn-sub f-xn syn-pi f-xm syn-pi syn-neg
    syn-add f-xm syn-pi syn-neg f-xn syn-pi syn-add f-xn syn-pi f-xm
    syn-pi syn-sub f-xn syn-pi f-xm syn-pi syn-neg syn-add f-xn syn-pi
    f-xm syn-pi syn-neg syn-add f-xn syn-pi f-xm syn-pi df-sub f-xn syn-pi
    f-xn syn-pi f-xm syn-pi syn-neg f-xm syn-pi syn-neg f-xn syn-pi
    ax-eq-refl f-xm syn-pi syn-neg f-xm syn-pi syn-neg f-xm syn-pi syn-neg
    f-xm syn-pi f-xm syn-pi f-xm syn-pi ax-eq-refl ax-neg-cong f-xm syn-pi
    syn-neg ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-xn syn-pi
    f-xm syn-pi syn-neg ax-add-comm lem-eq-trans ax-add-cong f-s0 syn-pi
    f-x0 syn-pi syn-neg f-xm syn-pi syn-add syn-add f-xm syn-pi syn-neg
    f-xn syn-pi syn-add syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xn
    syn-pi syn-add syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xn syn-pi
    syn-add syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi syn-add
    syn-add f-xm syn-pi syn-neg f-xn syn-pi syn-add syn-add f-s0 syn-pi
    f-x0 syn-pi syn-neg f-xm syn-pi syn-add f-xm syn-pi syn-neg f-xn
    syn-pi syn-add syn-add syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xn
    syn-pi syn-add syn-add f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi
    syn-add f-xm syn-pi syn-neg f-xn syn-pi syn-add ax-add-assoc f-s0
    syn-pi f-s0 syn-pi f-x0 syn-pi syn-neg f-xm syn-pi syn-add f-xm syn-pi
    syn-neg f-xn syn-pi syn-add syn-add f-x0 syn-pi syn-neg f-xn syn-pi
    syn-add f-s0 syn-pi ax-eq-refl f-x0 syn-pi syn-neg f-xm syn-pi syn-add
    f-xm syn-pi syn-neg f-xn syn-pi syn-add syn-add f-x0 syn-pi syn-neg
    f-xn syn-pi syn-add f-x0 syn-pi syn-neg f-xn syn-pi syn-add f-x0
    syn-pi syn-neg f-xm syn-pi syn-add f-xm syn-pi syn-neg f-xn syn-pi
    syn-add syn-add f-x0 syn-pi syn-neg f-xm syn-pi f-xm syn-pi syn-neg
    f-xn syn-pi syn-add syn-add syn-add f-x0 syn-pi syn-neg f-xn syn-pi
    syn-add f-x0 syn-pi syn-neg f-xm syn-pi f-xm syn-pi syn-neg f-xn
    syn-pi syn-add ax-add-assoc f-x0 syn-pi syn-neg f-x0 syn-pi syn-neg
    f-xm syn-pi f-xm syn-pi syn-neg f-xn syn-pi syn-add syn-add f-xn
    syn-pi f-x0 syn-pi syn-neg ax-eq-refl f-xm syn-pi f-xn syn-pi
    lem-cancel-head-pn ax-add-cong lem-eq-trans f-x0 syn-pi syn-neg f-xn
    syn-pi syn-add ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-s0
    syn-pi f-x0 syn-pi syn-neg f-xn syn-pi syn-add syn-add ax-eq-refl
    lem-eq-trans lem-eq-trans lem-eq-sym lem-eq-trans lem-eq-trans f-s0
    syn-pi f-xm syn-pi f-x0 syn-pi syn-sub syn-add f-lm f-xn syn-pi f-xm
    syn-pi syn-sub f-xn syn-pi f-xm syn-pi syn-sub f-lm f-s0 syn-pi f-xm
    syn-pi f-x0 syn-pi syn-sub syn-add f-lm f-s0 syn-pi f-xm f-x0 syn-ssub
    syn-pi syn-add f-s0 syn-pi f-xm syn-pi f-x0 syn-pi syn-sub syn-add
    f-lm f-s0 f-xm f-x0 syn-ssub syn-sadd syn-pi f-s0 syn-pi f-xm f-x0
    syn-ssub syn-pi syn-add f-s0 f-xm f-x0 syn-ssub syn-sadd syn-pi f-lm
    thm-twogear-inductive-step.1 lem-eq-sym f-s0 f-xm f-x0 syn-ssub
    ax-pi-add lem-eq-trans f-s0 syn-pi f-s0 syn-pi f-xm f-x0 syn-ssub
    syn-pi f-xm syn-pi f-x0 syn-pi syn-sub f-s0 syn-pi ax-eq-refl f-xm
    f-x0 thm-pi-sub-hom ax-add-cong lem-eq-trans lem-eq-sym f-xn syn-pi
    f-xm syn-pi syn-sub ax-eq-refl ax-add-cong lem-eq-trans $.
$}

$( --- 10. Family 6: Fermat-65537 Zero-Bias Reduction, LtHash1024 3-Way Merge, $)
$(         O(1) Sub-Handle Mount Re-Prefixing & Rateless IBLT Conservation --- $)
$( RoCAOS Theorem 6a (Fermat-65537 Zero-Bias Division-Free Limb Reduction): under `b + 1 = 0` $)
$( (`b = 2^16` in `F_65537`), `a + b*c = a - c` (`lo + 2^16*hi = lo - hi`) and $)
$( `(b - 1)*(b + 1) = b*b - 1` (`65535 * 65537 = 2^32 - 1`).                $)
${
  thm-fermat16-lo-minus-hi.1 $e |- ( ( b + 1 ) = 0 ) $.
  thm-fermat16-lo-minus-hi $p |- ( ( ( a + ( b * c ) ) = ( a - c ) ) /\ ( ( ( b - 1 ) * ( b + 1 ) ) = ( ( b * b ) - 1 ) ) ) $=
    f-a f-b f-c syn-mul syn-add f-a f-c syn-sub syn-weq f-b syn-1 syn-sub
    f-b syn-1 syn-add syn-mul f-b f-b syn-mul syn-1 syn-sub syn-weq f-a
    f-b f-c syn-mul syn-add f-a f-c syn-sub syn-0 f-c syn-mul syn-add f-a
    f-c syn-sub f-a f-b f-c syn-mul syn-add f-a f-c syn-sub f-b syn-1
    syn-add f-c syn-mul syn-add f-a f-c syn-sub syn-0 f-c syn-mul syn-add
    f-a f-b f-c syn-mul syn-add f-a f-b f-c syn-mul syn-add f-a f-c
    syn-sub f-b syn-1 syn-add f-c syn-mul syn-add f-a f-b f-c syn-mul
    syn-add f-a f-b f-c syn-mul syn-add f-a f-b f-c syn-mul syn-add f-a
    f-a f-b f-c syn-mul f-b f-c syn-mul f-a ax-eq-refl f-b f-c syn-mul f-b
    f-c syn-mul f-b f-c syn-mul f-b f-b f-c f-c f-b ax-eq-refl f-c
    ax-eq-refl ax-mul-cong f-b f-c syn-mul ax-eq-refl lem-eq-trans
    ax-add-cong f-a f-b f-c syn-mul syn-add ax-eq-refl lem-eq-trans f-a
    f-c syn-sub f-b syn-1 syn-add f-c syn-mul syn-add f-a f-b f-c syn-mul
    syn-add f-a f-c syn-sub f-b syn-1 syn-add f-c syn-mul syn-add f-a f-c
    syn-neg syn-add f-b f-c syn-mul f-c syn-add syn-add f-a f-b f-c
    syn-mul syn-add f-a f-c syn-sub f-a f-c syn-neg syn-add f-b syn-1
    syn-add f-c syn-mul f-b f-c syn-mul f-c syn-add f-a f-c syn-sub f-a
    f-c syn-neg syn-add f-a f-c syn-neg syn-add f-a f-c syn-sub f-a f-c
    syn-neg syn-add f-a f-c syn-neg syn-add f-a f-c df-sub f-a f-a f-c
    syn-neg f-c syn-neg f-a ax-eq-refl f-c syn-neg f-c syn-neg f-c syn-neg
    f-c f-c f-c ax-eq-refl ax-neg-cong f-c syn-neg ax-eq-refl lem-eq-trans
    ax-add-cong lem-eq-trans f-a f-c syn-neg syn-add ax-eq-refl
    lem-eq-trans f-b syn-1 syn-add f-c syn-mul syn-1 f-b syn-add f-c
    syn-mul f-b f-c syn-mul f-c syn-add f-b syn-1 syn-add syn-1 f-b
    syn-add f-c f-c f-b syn-1 syn-add f-b syn-1 syn-add syn-1 f-b syn-add
    f-b f-b syn-1 syn-1 f-b ax-eq-refl syn-1 ax-eq-refl ax-add-cong f-b
    syn-1 ax-add-comm lem-eq-trans f-c ax-eq-refl ax-mul-cong syn-1 f-b
    syn-add f-c syn-mul f-c f-b f-c syn-mul syn-add f-b f-c syn-mul f-c
    syn-add syn-1 f-b syn-add f-c syn-mul syn-1 f-c syn-mul f-b f-c
    syn-mul syn-add f-c f-b f-c syn-mul syn-add syn-1 f-b f-c
    lem-distrib-r syn-1 f-c syn-mul f-c f-b f-c syn-mul f-b f-c syn-mul
    f-c lem-one-mul f-b f-c syn-mul ax-eq-refl ax-add-cong lem-eq-trans
    f-c f-b f-c syn-mul ax-add-comm lem-eq-trans lem-eq-trans ax-add-cong
    f-a f-c syn-neg syn-add f-b f-c syn-mul f-c syn-add syn-add f-a f-b
    f-c syn-mul syn-add f-a f-b f-c syn-mul syn-add f-a f-c syn-neg
    syn-add f-b f-c syn-mul f-c syn-add syn-add f-a f-c syn-neg f-b f-c
    syn-mul f-c syn-add syn-add syn-add f-a f-b f-c syn-mul syn-add f-a
    f-c syn-neg f-b f-c syn-mul f-c syn-add ax-add-assoc f-a f-a f-c
    syn-neg f-b f-c syn-mul f-c syn-add syn-add f-b f-c syn-mul f-a
    ax-eq-refl f-c syn-neg f-b f-c syn-mul f-c syn-add syn-add f-b f-c
    syn-mul syn-0 syn-add f-b f-c syn-mul f-c syn-neg f-b f-c syn-mul f-c
    syn-add syn-add f-b f-c syn-mul f-c syn-neg f-c syn-add syn-add f-b
    f-c syn-mul syn-0 syn-add f-c syn-neg f-b f-c syn-mul f-c
    lem-add-left-comm f-b f-c syn-mul f-b f-c syn-mul f-c syn-neg f-c
    syn-add syn-0 f-b f-c syn-mul ax-eq-refl f-c lem-neg-add ax-add-cong
    lem-eq-trans f-b f-c syn-mul ax-add-zero lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-b f-c syn-mul syn-add ax-eq-refl lem-eq-trans
    lem-eq-trans lem-eq-sym lem-eq-trans f-a f-c syn-sub f-a f-c syn-sub
    f-b syn-1 syn-add f-c syn-mul syn-0 f-c syn-mul f-a f-c syn-sub
    ax-eq-refl f-b syn-1 syn-add syn-0 f-c f-c thm-fermat16-lo-minus-hi.1
    f-c ax-eq-refl ax-mul-cong ax-add-cong lem-eq-trans f-a f-c syn-sub
    syn-0 f-c syn-mul syn-add f-a f-c syn-neg syn-add f-a f-c syn-sub f-a
    f-c syn-sub syn-0 f-c syn-mul syn-add f-a f-c syn-neg syn-add syn-0
    syn-add f-a f-c syn-neg syn-add f-a f-c syn-sub f-a f-c syn-neg
    syn-add syn-0 f-c syn-mul syn-0 f-a f-c syn-sub f-a f-c syn-neg
    syn-add f-a f-c syn-neg syn-add f-a f-c syn-sub f-a f-c syn-neg
    syn-add f-a f-c syn-neg syn-add f-a f-c df-sub f-a f-a f-c syn-neg f-c
    syn-neg f-a ax-eq-refl f-c syn-neg f-c syn-neg f-c syn-neg f-c f-c f-c
    ax-eq-refl ax-neg-cong f-c syn-neg ax-eq-refl lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-c syn-neg syn-add ax-eq-refl lem-eq-trans syn-0 f-c
    syn-mul syn-0 f-c syn-mul syn-0 syn-0 syn-0 f-c f-c syn-0 ax-eq-refl
    f-c ax-eq-refl ax-mul-cong f-c lem-zero-mul lem-eq-trans ax-add-cong
    f-a f-c syn-neg syn-add ax-add-zero lem-eq-trans f-a f-c syn-sub f-a
    f-c syn-neg syn-add f-a f-c syn-sub f-a f-c syn-neg syn-add f-a f-c
    syn-neg syn-add f-a f-c syn-sub f-a f-c syn-neg syn-add f-a f-c
    syn-neg syn-add f-a f-c df-sub f-a f-a f-c syn-neg f-c syn-neg f-a
    ax-eq-refl f-c syn-neg f-c syn-neg f-c syn-neg f-c f-c f-c ax-eq-refl
    ax-neg-cong f-c syn-neg ax-eq-refl lem-eq-trans ax-add-cong
    lem-eq-trans f-a f-c syn-neg syn-add ax-eq-refl lem-eq-trans
    lem-eq-sym lem-eq-trans lem-eq-trans f-b syn-1 syn-sub f-b syn-1
    syn-add syn-mul syn-1 syn-neg f-b f-b syn-mul syn-add f-b f-b syn-mul
    syn-1 syn-sub f-b syn-1 syn-sub f-b syn-1 syn-add syn-mul syn-1
    syn-neg f-b syn-add syn-1 f-b syn-add syn-mul syn-1 syn-neg f-b f-b
    syn-mul syn-add f-b syn-1 syn-sub syn-1 syn-neg f-b syn-add f-b syn-1
    syn-add syn-1 f-b syn-add f-b syn-1 syn-sub f-b syn-1 syn-neg syn-add
    syn-1 syn-neg f-b syn-add f-b syn-1 syn-sub f-b syn-1 syn-neg syn-add
    f-b syn-1 syn-neg syn-add f-b syn-1 df-sub f-b f-b syn-1 syn-neg syn-1
    syn-neg f-b ax-eq-refl syn-1 syn-neg syn-1 syn-neg syn-1 syn-neg syn-1
    syn-1 syn-1 ax-eq-refl ax-neg-cong syn-1 syn-neg ax-eq-refl
    lem-eq-trans ax-add-cong lem-eq-trans f-b syn-1 syn-neg ax-add-comm
    lem-eq-trans f-b syn-1 syn-add f-b syn-1 syn-add syn-1 f-b syn-add f-b
    f-b syn-1 syn-1 f-b ax-eq-refl syn-1 ax-eq-refl ax-add-cong f-b syn-1
    ax-add-comm lem-eq-trans ax-mul-cong syn-1 syn-neg f-b syn-add syn-1
    f-b syn-add syn-mul syn-1 syn-neg f-b syn-neg syn-add f-b f-b f-b
    syn-mul syn-add syn-add syn-1 syn-neg f-b f-b syn-mul syn-add syn-1
    syn-neg f-b syn-add syn-1 f-b syn-add syn-mul syn-1 syn-neg syn-1 f-b
    syn-add syn-mul f-b syn-1 f-b syn-add syn-mul syn-add syn-1 syn-neg
    f-b syn-neg syn-add f-b f-b f-b syn-mul syn-add syn-add syn-1 syn-neg
    f-b syn-1 f-b syn-add lem-distrib-r syn-1 syn-neg syn-1 f-b syn-add
    syn-mul syn-1 syn-neg f-b syn-neg syn-add f-b syn-1 f-b syn-add
    syn-mul f-b f-b f-b syn-mul syn-add syn-1 syn-neg syn-1 f-b syn-add
    syn-mul syn-1 syn-neg f-b syn-neg syn-add syn-1 syn-neg f-b syn-neg
    syn-add syn-1 syn-neg syn-1 f-b syn-add syn-mul syn-1 syn-neg syn-1
    syn-mul syn-1 syn-neg f-b syn-mul syn-add syn-1 syn-neg f-b syn-neg
    syn-add syn-1 syn-neg syn-1 f-b ax-distrib syn-1 syn-neg syn-1 syn-mul
    syn-1 syn-neg syn-1 syn-neg f-b syn-mul f-b syn-neg syn-1 syn-neg
    syn-1 syn-mul syn-1 syn-1 syn-mul syn-neg syn-1 syn-neg syn-1 syn-1
    lem-mul-neg-l syn-1 syn-1 syn-mul syn-1 syn-1 lem-one-mul ax-neg-cong
    lem-eq-trans syn-1 syn-neg f-b syn-mul syn-1 f-b syn-mul syn-neg f-b
    syn-neg syn-1 f-b lem-mul-neg-l syn-1 f-b syn-mul f-b f-b lem-one-mul
    ax-neg-cong lem-eq-trans ax-add-cong lem-eq-trans syn-1 syn-neg f-b
    syn-neg syn-add ax-eq-refl lem-eq-trans f-b syn-1 f-b syn-add syn-mul
    f-b f-b f-b syn-mul syn-add f-b f-b f-b syn-mul syn-add f-b syn-1 f-b
    syn-add syn-mul f-b syn-1 syn-mul f-b f-b syn-mul syn-add f-b f-b f-b
    syn-mul syn-add f-b syn-1 f-b ax-distrib f-b syn-1 syn-mul f-b f-b f-b
    syn-mul f-b f-b syn-mul f-b ax-mul-one f-b f-b syn-mul ax-eq-refl
    ax-add-cong lem-eq-trans f-b f-b f-b syn-mul syn-add ax-eq-refl
    lem-eq-trans ax-add-cong lem-eq-trans syn-1 syn-neg f-b syn-neg
    syn-add f-b f-b f-b syn-mul syn-add syn-add syn-1 syn-neg f-b f-b
    syn-mul syn-add syn-1 syn-neg f-b f-b syn-mul syn-add syn-1 syn-neg
    f-b syn-neg syn-add f-b f-b f-b syn-mul syn-add syn-add syn-1 syn-neg
    f-b syn-neg f-b f-b f-b syn-mul syn-add syn-add syn-add syn-1 syn-neg
    f-b f-b syn-mul syn-add syn-1 syn-neg f-b syn-neg f-b f-b f-b syn-mul
    syn-add ax-add-assoc syn-1 syn-neg syn-1 syn-neg f-b syn-neg f-b f-b
    f-b syn-mul syn-add syn-add f-b f-b syn-mul syn-1 syn-neg ax-eq-refl
    f-b f-b f-b syn-mul lem-cancel-head-np ax-add-cong lem-eq-trans syn-1
    syn-neg f-b f-b syn-mul syn-add ax-eq-refl lem-eq-trans lem-eq-trans
    lem-eq-trans f-b f-b syn-mul syn-1 syn-sub syn-1 syn-neg f-b f-b
    syn-mul syn-add f-b f-b syn-mul syn-1 syn-sub f-b f-b syn-mul syn-1
    syn-neg syn-add syn-1 syn-neg f-b f-b syn-mul syn-add f-b f-b syn-mul
    syn-1 syn-sub f-b f-b syn-mul syn-1 syn-neg syn-add f-b f-b syn-mul
    syn-1 syn-neg syn-add f-b f-b syn-mul syn-1 df-sub f-b f-b syn-mul f-b
    f-b syn-mul syn-1 syn-neg syn-1 syn-neg f-b f-b syn-mul f-b f-b
    syn-mul f-b f-b syn-mul f-b f-b f-b f-b f-b ax-eq-refl f-b ax-eq-refl
    ax-mul-cong f-b f-b syn-mul ax-eq-refl lem-eq-trans syn-1 syn-neg
    syn-1 syn-neg syn-1 syn-neg syn-1 syn-1 syn-1 ax-eq-refl ax-neg-cong
    syn-1 syn-neg ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-b f-b
    syn-mul syn-1 syn-neg ax-add-comm lem-eq-trans lem-eq-sym lem-eq-trans
    ax-and-i $.
$}

$( Subtraction congruence in the `solid` (`F_65537^1024`) module.           $)
${
  lem-ssub-cong.1        $e |- ( s1 =s s2 ) $.
  lem-ssub-cong.2        $e |- ( x1 =s x2 ) $.
  lem-ssub-cong $p |- ( ( s1 -s x1 ) =s ( s2 -s x2 ) ) $=
    f-s1 f-x1 syn-ssub f-s2 f-x2 syn-sneg syn-sadd f-s2 f-x2 syn-ssub f-s1
    f-x1 syn-ssub f-s1 f-x1 syn-sneg syn-sadd f-s2 f-x2 syn-sneg syn-sadd
    f-s1 f-x1 df-ssub f-s1 f-s2 f-x1 syn-sneg f-x2 syn-sneg
    lem-ssub-cong.1 f-x1 f-x2 lem-ssub-cong.2 ax-sneg-cong ax-sadd-cong
    ax-eqs-trans f-s2 f-x2 syn-ssub f-s2 f-x2 syn-sneg syn-sadd f-s2 f-x2
    df-ssub ax-eqs-sym ax-eqs-trans $.
$}

$( Additive cancellation `((s1 +s s2) -s s2) =s s1` in `F_65537^1024`.      $)
lem-sadd-cancel-sub $p |- ( ( ( s1 +s s2 ) -s s2 ) =s s1 ) $=
  f-s1 f-s2 syn-sadd f-s2 syn-ssub f-s1 syn-s0 syn-sadd f-s1 f-s1 f-s2
  syn-sadd f-s2 syn-ssub f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-sadd f-s1
  syn-s0 syn-sadd f-s1 f-s2 syn-sadd f-s2 syn-ssub f-s1 f-s2 syn-sadd
  f-s2 syn-sneg syn-sadd f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-sadd f-s1
  f-s2 syn-sadd f-s2 df-ssub f-s1 f-s2 f-s2 syn-sneg ax-sadd-assoc
  ax-eqs-trans f-s1 f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-s0 f-s1
  ax-eqs-refl f-s2 ax-sadd-neg ax-sadd-cong ax-eqs-trans f-s1
  ax-sadd-zero ax-eqs-trans $.

$( Inverse cancellation `((s1 -s s2) +s s2) =s s1` in `F_65537^1024`.       $)
lem-ssub-add-cancel $p |- ( ( ( s1 -s s2 ) +s s2 ) =s s1 ) $=
  f-s1 f-s2 syn-ssub f-s2 syn-sadd f-s1 syn-s0 syn-sadd f-s1 f-s1 f-s2
  syn-ssub f-s2 syn-sadd f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-sadd f-s1
  syn-s0 syn-sadd f-s1 f-s2 syn-ssub f-s2 syn-sadd f-s1 f-s2 syn-sneg
  f-s2 syn-sadd syn-sadd f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-sadd f-s1
  f-s2 syn-ssub f-s2 syn-sadd f-s1 f-s2 syn-sneg syn-sadd f-s2 syn-sadd
  f-s1 f-s2 syn-sneg f-s2 syn-sadd syn-sadd f-s1 f-s2 syn-ssub f-s1 f-s2
  syn-sneg syn-sadd f-s2 f-s2 f-s1 f-s2 df-ssub f-s2 ax-eqs-refl
  ax-sadd-cong f-s1 f-s2 syn-sneg f-s2 ax-sadd-assoc ax-eqs-trans f-s1
  f-s1 f-s2 syn-sneg f-s2 syn-sadd f-s2 f-s2 syn-sneg syn-sadd f-s1
  ax-eqs-refl f-s2 syn-sneg f-s2 ax-sadd-comm ax-sadd-cong ax-eqs-trans
  f-s1 f-s1 f-s2 f-s2 syn-sneg syn-sadd syn-s0 f-s1 ax-eqs-refl f-s2
  ax-sadd-neg ax-sadd-cong ax-eqs-trans f-s1 ax-sadd-zero ax-eqs-trans $.

$( Right commutativity `((s1 +s s2) +s s3) =s ((s1 +s s3) +s s2)` in `F_65537^1024`. $)
lem-sadd-right-comm $p |- ( ( ( s1 +s s2 ) +s s3 ) =s ( ( s1 +s s3 ) +s s2 ) ) $=
  f-s1 f-s2 syn-sadd f-s3 syn-sadd f-s1 f-s3 f-s2 syn-sadd syn-sadd f-s1
  f-s3 syn-sadd f-s2 syn-sadd f-s1 f-s2 syn-sadd f-s3 syn-sadd f-s1 f-s2
  f-s3 syn-sadd syn-sadd f-s1 f-s3 f-s2 syn-sadd syn-sadd f-s1 f-s2 f-s3
  ax-sadd-assoc f-s1 f-s1 f-s2 f-s3 syn-sadd f-s3 f-s2 syn-sadd f-s1
  ax-eqs-refl f-s2 f-s3 ax-sadd-comm ax-sadd-cong ax-eqs-trans f-s1 f-s3
  syn-sadd f-s2 syn-sadd f-s1 f-s3 f-s2 syn-sadd syn-sadd f-s1 f-s3 f-s2
  ax-sadd-assoc ax-eqs-sym ax-eqs-trans $.

$( RoCAOS Theorem 6b (O(1) Homomorphic 3-Way LtHash1024 Merge Law): 3-way merge $)
$( `s1 +s (s2 -s s0)` commutes symmetrically with `s2 +s (s1 -s s0)` and composes $)
$( disjoint branch deltas `(s0 +s x1) +s ((s0 +s x2) -s s0) =s s0 +s (x1 +s x2)`. $)
thm-lthash-3way-merge-comm $p |- ( ( ( s1 +s ( s2 -s s0 ) ) =s ( s2 +s ( s1 -s s0 ) ) ) /\ ( ( ( s0 +s x1 ) +s ( ( s0 +s x2 ) -s s0 ) ) =s ( s0 +s ( x1 +s x2 ) ) ) ) $=
  f-s1 f-s2 f-s0 syn-ssub syn-sadd f-s2 f-s1 f-s0 syn-ssub syn-sadd
  syn-weqs f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0 syn-ssub syn-sadd
  f-s0 f-x1 f-x2 syn-sadd syn-sadd syn-weqs f-s1 f-s2 f-s0 syn-ssub
  syn-sadd f-s2 f-s1 f-s0 syn-sneg syn-sadd syn-sadd f-s2 f-s1 f-s0
  syn-ssub syn-sadd f-s1 f-s2 f-s0 syn-ssub syn-sadd f-s2 f-s1 syn-sadd
  f-s0 syn-sneg syn-sadd f-s2 f-s1 f-s0 syn-sneg syn-sadd syn-sadd f-s1
  f-s2 f-s0 syn-ssub syn-sadd f-s1 f-s2 syn-sadd f-s0 syn-sneg syn-sadd
  f-s2 f-s1 syn-sadd f-s0 syn-sneg syn-sadd f-s1 f-s2 f-s0 syn-ssub
  syn-sadd f-s1 f-s2 f-s0 syn-sneg syn-sadd syn-sadd f-s1 f-s2 syn-sadd
  f-s0 syn-sneg syn-sadd f-s1 f-s1 f-s2 f-s0 syn-ssub f-s2 f-s0 syn-sneg
  syn-sadd f-s1 ax-eqs-refl f-s2 f-s0 df-ssub ax-sadd-cong f-s1 f-s2
  syn-sadd f-s0 syn-sneg syn-sadd f-s1 f-s2 f-s0 syn-sneg syn-sadd
  syn-sadd f-s1 f-s2 f-s0 syn-sneg ax-sadd-assoc ax-eqs-sym ax-eqs-trans
  f-s1 f-s2 syn-sadd f-s2 f-s1 syn-sadd f-s0 syn-sneg f-s0 syn-sneg f-s1
  f-s2 ax-sadd-comm f-s0 syn-sneg ax-eqs-refl ax-sadd-cong ax-eqs-trans
  f-s2 f-s1 f-s0 syn-sneg ax-sadd-assoc ax-eqs-trans f-s2 f-s2 f-s1 f-s0
  syn-sneg syn-sadd f-s1 f-s0 syn-ssub f-s2 ax-eqs-refl f-s1 f-s0
  syn-ssub f-s1 f-s0 syn-sneg syn-sadd f-s1 f-s0 df-ssub ax-eqs-sym
  ax-sadd-cong ax-eqs-trans f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0
  syn-ssub syn-sadd f-s0 f-x1 syn-sadd f-x2 syn-sadd f-s0 f-x1 f-x2
  syn-sadd syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2
  syn-sadd f-s0 syn-ssub f-x2 f-s0 f-x1 syn-sadd ax-eqs-refl f-s0 f-x2
  syn-sadd f-s0 syn-ssub f-x2 f-s0 syn-sadd f-s0 syn-ssub f-x2 f-s0 f-x2
  syn-sadd f-x2 f-s0 syn-sadd f-s0 f-s0 f-s0 f-x2 ax-sadd-comm f-s0
  ax-eqs-refl lem-ssub-cong f-x2 f-s0 lem-sadd-cancel-sub ax-eqs-trans
  ax-sadd-cong f-s0 f-x1 f-x2 ax-sadd-assoc ax-eqs-trans ax-and-i $.

$( RoCAOS Theorem 6c (O(1) Sub-Handle Mount Re-Prefixing Telescopic Cancellation): $)
$( moving a mounted sub-handle from prefix `p1` (`x1`) to `p2` (`x2`) replaces `x1` by `x2` $)
$( with zero residual drift `(((s0 +s x1) -s x1) +s x2) =s (s0 +s x2)` and round-trips exactly. $)
thm-lthash-mount-move-cancel $p |- ( ( ( ( ( s0 +s x1 ) -s x1 ) +s x2 ) =s ( s0 +s x2 ) ) /\ ( ( ( ( ( ( s0 +s x1 ) -s x1 ) +s x2 ) -s x2 ) +s x1 ) =s ( s0 +s x1 ) ) ) $=
  f-s0 f-x1 syn-sadd f-x1 syn-ssub f-x2 syn-sadd f-s0 f-x2 syn-sadd
  syn-weqs f-s0 f-x1 syn-sadd f-x1 syn-ssub f-x2 syn-sadd f-x2 syn-ssub
  f-x1 syn-sadd f-s0 f-x1 syn-sadd syn-weqs f-s0 f-x1 syn-sadd f-x1
  syn-ssub f-s0 f-x2 f-x2 f-s0 f-x1 lem-sadd-cancel-sub f-x2 ax-eqs-refl
  ax-sadd-cong f-s0 f-x1 syn-sadd f-x1 syn-ssub f-x2 syn-sadd f-x2
  syn-ssub f-x1 syn-sadd f-s0 f-x2 syn-sadd f-x2 syn-ssub f-x1 syn-sadd
  f-s0 f-x1 syn-sadd f-s0 f-x1 syn-sadd f-x1 syn-ssub f-x2 syn-sadd f-x2
  syn-ssub f-s0 f-x2 syn-sadd f-x2 syn-ssub f-x1 f-x1 f-s0 f-x1 syn-sadd
  f-x1 syn-ssub f-x2 syn-sadd f-s0 f-x2 syn-sadd f-x2 f-x2 f-s0 f-x1
  syn-sadd f-x1 syn-ssub f-s0 f-x2 f-x2 f-s0 f-x1 lem-sadd-cancel-sub
  f-x2 ax-eqs-refl ax-sadd-cong f-x2 ax-eqs-refl lem-ssub-cong f-x1
  ax-eqs-refl ax-sadd-cong f-s0 f-x2 syn-sadd f-x2 syn-ssub f-s0 f-x1
  f-x1 f-s0 f-x2 lem-sadd-cancel-sub f-x1 ax-eqs-refl ax-sadd-cong
  ax-eqs-trans ax-and-i $.

$( RoCAOS Theorem 6d (Rateless IBLT Symmetric-Difference LtHash1024 Conservation): $)
$( whenever `(s1 -s x1) =s (s2 -s x2)` (shared workspace core after peeling `localOnly = x1` $)
$( and `remoteOnly = x2`), `((s1 +s x2) -s x1) =s s2` recovers the exact remote commitment. $)
${
  thm-lthash-iblt-diff-verify.1 $e |- ( ( s1 -s x1 ) =s ( s2 -s x2 ) ) $.
  thm-lthash-iblt-diff-verify $p |- ( ( ( s1 +s x2 ) -s x1 ) =s s2 ) $=
    f-s1 f-x2 syn-sadd f-x1 syn-ssub f-s2 f-x2 syn-ssub f-x2 syn-sadd f-s2
    f-s1 f-x2 syn-sadd f-x1 syn-ssub f-s1 f-x1 syn-ssub f-x2 syn-sadd f-s2
    f-x2 syn-ssub f-x2 syn-sadd f-s1 f-x2 syn-sadd f-x1 syn-ssub f-s1 f-x1
    syn-sneg syn-sadd f-x2 syn-sadd f-s1 f-x1 syn-ssub f-x2 syn-sadd f-s1
    f-x2 syn-sadd f-x1 syn-ssub f-s1 f-x2 syn-sadd f-x1 syn-sneg syn-sadd
    f-s1 f-x1 syn-sneg syn-sadd f-x2 syn-sadd f-s1 f-x2 syn-sadd f-x1
    df-ssub f-s1 f-x2 f-x1 syn-sneg lem-sadd-right-comm ax-eqs-trans f-s1
    f-x1 syn-sneg syn-sadd f-s1 f-x1 syn-ssub f-x2 f-x2 f-s1 f-x1 syn-ssub
    f-s1 f-x1 syn-sneg syn-sadd f-s1 f-x1 df-ssub ax-eqs-sym f-x2
    ax-eqs-refl ax-sadd-cong ax-eqs-trans f-s1 f-x1 syn-ssub f-s2 f-x2
    syn-ssub f-x2 f-x2 thm-lthash-iblt-diff-verify.1 f-x2 ax-eqs-refl
    ax-sadd-cong ax-eqs-trans f-s2 f-x2 lem-ssub-add-cancel ax-eqs-trans $.
$}

$( --- 11. Wave 2: order on counters, disjunction, propositional rules ---  $)
$c nat suc 0n =n lt \/ $.
$v q0 q1 q2 q3 q4 q5 q6 q7 q8 q9 q10 q11 $.
f-q0       $f wff q0 $.
f-q1       $f wff q1 $.
f-q2       $f wff q2 $.
f-q3       $f wff q3 $.
f-q4       $f wff q4 $.
f-q5       $f wff q5 $.
f-q6       $f wff q6 $.
f-q7       $f wff q7 $.
f-q8       $f wff q8 $.
f-q9       $f wff q9 $.
f-q10      $f wff q10 $.
f-q11      $f wff q11 $.
$v nj nw ns nn nm ne na nd nh $.
f-nj       $f nat nj $.
f-nw       $f nat nw $.
f-ns       $f nat ns $.
f-nn       $f nat nn $.
f-nm       $f nat nm $.
f-ne       $f nat ne $.
f-na       $f nat na $.
f-nd       $f nat nd $.
f-nh       $f nat nh $.
syn-wo           $a wff ( ph \/ ps ) $.
syn-n0           $a nat 0n $.
syn-suc          $a nat suc nj $.
syn-neqw         $a wff ( nj =n nw ) $.
syn-wlt          $a wff ( nj lt nw ) $.
ax-and-pr                $a |- ( ph -> ( ps -> ( ph /\ ps ) ) ) $.
ax-or-il                 $a |- ( ph -> ( ph \/ ps ) ) $.
ax-or-ir                 $a |- ( ps -> ( ph \/ ps ) ) $.
ax-or-e                  $a |- ( ( ph -> ch ) -> ( ( ps -> ch ) -> ( ( ph \/ ps ) -> ch ) ) ) $.
ax-neq-refl              $a |- ( nj =n nj ) $.
ax-neq-sym               $a |- ( ( nj =n nw ) -> ( nw =n nj ) ) $.
ax-neq-trans             $a |- ( ( nj =n nw ) -> ( ( nw =n ns ) -> ( nj =n ns ) ) ) $.
ax-suc-cong              $a |- ( ( nj =n nw ) -> ( suc nj =n suc nw ) ) $.
ax-lt-irr                $a |- ~ ( nj lt nj ) $.
ax-lt-trans              $a |- ( ( nj lt nw ) -> ( ( nw lt ns ) -> ( nj lt ns ) ) ) $.
ax-lt-cong-l             $a |- ( ( nj =n nw ) -> ( ( nj lt ns ) -> ( nw lt ns ) ) ) $.
ax-lt-cong-r             $a |- ( ( nw =n ns ) -> ( ( nj lt nw ) -> ( nj lt ns ) ) ) $.
ax-lt-suc                $a |- ( nj lt suc nj ) $.
ax-lt-suc-mono           $a |- ( ( nj lt nw ) -> ( suc nj lt suc nw ) ) $.

$( Modus ponens under an antecedent.                                        $)
${
  lem-mpd.1              $e |- ( ph -> ps ) $.
  lem-mpd.2              $e |- ( ph -> ( ps -> ch ) ) $.
  lem-mpd $p |- ( ph -> ch ) $=
    f-ph f-ps syn-wi f-ph f-ch syn-wi lem-mpd.1 f-ph f-ps f-ch syn-wi
    syn-wi f-ph f-ps syn-wi f-ph f-ch syn-wi syn-wi lem-mpd.2 f-ph f-ps
    f-ch ax-2 ax-mp ax-mp $.
$}

$( Conjoin two consequents.                                                 $)
${
  lem-jca.1              $e |- ( ph -> ps ) $.
  lem-jca.2              $e |- ( ph -> ch ) $.
  lem-jca $p |- ( ph -> ( ps /\ ch ) ) $=
    f-ph f-ch f-ps f-ch syn-wa lem-jca.2 f-ph f-ps f-ch f-ps f-ch syn-wa
    syn-wi lem-jca.1 f-ps f-ch ax-and-pr lem-syl lem-mpd $.
$}

$( Contraposition.                                                          $)
${
  lem-con3.1             $e |- ( ph -> ps ) $.
  lem-con3 $p |- ( ~ ps -> ~ ph ) $=
    f-ph syn-wn syn-wn f-ps syn-wn syn-wn syn-wi f-ps syn-wn f-ph syn-wn
    syn-wi f-ph syn-wn syn-wn f-ps f-ps syn-wn syn-wn f-ph syn-wn syn-wn
    f-ph f-ps f-ph lem-notnotr lem-con3.1 lem-syl f-ps lem-notnot1 lem-syl
    f-ph syn-wn f-ps syn-wn ax-3 ax-mp $.
$}

$( Case analysis.                                                           $)
${
  lem-cases.1            $e |- ( ph -> ps ) $.
  lem-cases.2            $e |- ( ~ ph -> ps ) $.
  lem-cases $p |- ps $=
    f-ps syn-wn f-ps syn-wi f-ps f-ps syn-wn f-ph syn-wn f-ps f-ph f-ps
    lem-cases.1 lem-con3 lem-cases.2 lem-syl f-ps syn-wn f-ps syn-wn f-ps
    syn-wi syn-wn syn-wi f-ps syn-wn f-ps syn-wi f-ps syn-wi f-ps syn-wn
    f-ps f-ps syn-wn f-ps syn-wi syn-wn f-ps syn-wn f-ph syn-wn f-ps f-ph
    f-ps lem-cases.1 lem-con3 lem-cases.2 lem-syl f-ps syn-wn f-ps syn-wn
    f-ps syn-wi syn-wn syn-wn f-ps syn-wn syn-wi f-ps f-ps syn-wn f-ps
    syn-wi syn-wn syn-wi f-ps syn-wn f-ps syn-wn f-ps syn-wi syn-wn syn-wn
    ax-1 f-ps syn-wn f-ps syn-wi syn-wn f-ps ax-3 lem-syl lem-mpd f-ps
    f-ps syn-wn f-ps syn-wi ax-3 ax-mp ax-mp $.
$}

$( Reductio ad absurdum.                                                    $)
${
  lem-refute.1           $e |- ( ph -> ps ) $.
  lem-refute.2           $e |- ( ph -> ~ ps ) $.
  lem-refute $p |- ~ ph $=
    f-ph f-ph syn-wn f-ph f-ps syn-wn syn-wn f-ph syn-wn f-ph f-ps f-ps
    syn-wn syn-wn lem-refute.1 f-ps lem-notnot1 lem-syl f-ph f-ps syn-wn
    lem-refute.2 lem-con3 lem-syl f-ph syn-wn lem-id lem-cases $.
$}

$( Disjunction elimination.                                                 $)
${
  lem-jao.1              $e |- ( ph -> ch ) $.
  lem-jao.2              $e |- ( ps -> ch ) $.
  lem-jao $p |- ( ( ph \/ ps ) -> ch ) $=
    f-ps f-ch syn-wi f-ph f-ps syn-wo f-ch syn-wi lem-jao.2 f-ph f-ch
    syn-wi f-ps f-ch syn-wi f-ph f-ps syn-wo f-ch syn-wi syn-wi lem-jao.1
    f-ph f-ps f-ch ax-or-e ax-mp ax-mp $.
$}

$( --- 12. P11: Rolling WAL / Snapshot Unlink Crash Safety ---              $)
$( P11a: at every cut (any values of new, unl, dsync) recovery succeeds, and an unlinked $)
$( segment implies the new snapshot is installed. Guards: unlink only after fsync(dir). $)
${
  thm-wal-crash-recoverable.1 $e |- ( q1 -> q2 ) $.
  thm-wal-crash-recoverable.2 $e |- ( q2 -> q0 ) $.
  thm-wal-crash-recoverable.3 $e |- ( ~ q1 -> q3 ) $.
  thm-wal-crash-recoverable.4 $e |- ( q0 -> q4 ) $.
  thm-wal-crash-recoverable.5 $e |- ( ( ~ q0 /\ q3 ) -> q4 ) $.
  thm-wal-crash-recoverable $p |- ( q4 /\ ( q1 -> q0 ) ) $=
    f-q4 f-q1 f-q0 syn-wi f-q0 f-q4 thm-wal-crash-recoverable.4 f-q0
    syn-wn f-q0 syn-wn f-q3 syn-wa f-q4 f-q0 syn-wn f-q0 syn-wn f-q3 f-q0
    syn-wn lem-id f-q0 syn-wn f-q1 syn-wn f-q3 f-q0 syn-wn f-q2 syn-wn
    f-q1 syn-wn f-q2 f-q0 thm-wal-crash-recoverable.2 lem-con3 f-q1 f-q2
    thm-wal-crash-recoverable.1 lem-con3 lem-syl
    thm-wal-crash-recoverable.3 lem-syl lem-jca
    thm-wal-crash-recoverable.5 lem-syl lem-cases f-q1 f-q2 f-q0
    thm-wal-crash-recoverable.1 thm-wal-crash-recoverable.2 lem-syl
    ax-and-i $.
$}

$( P11b: no segment is both unlinked and read by recovery. Unlink takes only j < watermark, $)
$( and replay from the installed snapshot reads only j >= watermark.        $)
${
  thm-wal-no-unlinked-ref.1 $e |- ( q5 -> ( nj lt nw ) ) $.
  thm-wal-no-unlinked-ref.2 $e |- ( q5 -> q0 ) $.
  thm-wal-no-unlinked-ref.3 $e |- ( ( q0 /\ q6 ) -> q7 ) $.
  thm-wal-no-unlinked-ref.4 $e |- ( q7 -> ~ ( nj lt nw ) ) $.
  thm-wal-no-unlinked-ref $p |- ~ ( q5 /\ q6 ) $=
    f-q5 f-q6 syn-wa f-nj f-nw syn-wlt f-q5 f-q6 syn-wa f-q5 f-nj f-nw
    syn-wlt f-q5 f-q6 syn-wa f-q5 f-q6 syn-wa f-q5 f-q5 f-q6 syn-wa lem-id
    f-q5 f-q6 ax-and-el lem-syl thm-wal-no-unlinked-ref.1 lem-syl f-q5
    f-q6 syn-wa f-q7 f-nj f-nw syn-wlt syn-wn f-q5 f-q6 syn-wa f-q0 f-q6
    syn-wa f-q7 f-q5 f-q6 syn-wa f-q0 f-q6 f-q5 f-q6 syn-wa f-q5 f-q0 f-q5
    f-q6 syn-wa f-q5 f-q6 syn-wa f-q5 f-q5 f-q6 syn-wa lem-id f-q5 f-q6
    ax-and-el lem-syl thm-wal-no-unlinked-ref.2 lem-syl f-q5 f-q6 syn-wa
    f-q5 f-q6 syn-wa f-q6 f-q5 f-q6 syn-wa lem-id f-q5 f-q6 ax-and-er
    lem-syl lem-jca thm-wal-no-unlinked-ref.3 lem-syl
    thm-wal-no-unlinked-ref.4 lem-syl lem-refute $.
$}

$( Ex falso: `~ ph -> ( ph -> ps )`.                                        $)
lem-notg $p |- ( ~ ph -> ( ph -> ps ) ) $=
  f-ph syn-wn f-ps syn-wn f-ph syn-wn syn-wi f-ph f-ps syn-wi f-ph
  syn-wn f-ps syn-wn ax-1 f-ps f-ph ax-3 lem-syl $.

$( Syllogism under an antecedent.                                           $)
${
  lem-syld.1             $e |- ( ph -> ( q9 -> ps ) ) $.
  lem-syld.2             $e |- ( ph -> ( ps -> ch ) ) $.
  lem-syld $p |- ( ph -> ( q9 -> ch ) ) $=
    f-ph f-q9 f-ps syn-wi f-q9 f-ch syn-wi lem-syld.1 f-ph f-q9 f-ps f-ch
    syn-wi syn-wi f-q9 f-ps syn-wi f-q9 f-ch syn-wi syn-wi f-ph f-ps f-ch
    syn-wi f-q9 f-ps f-ch syn-wi syn-wi lem-syld.2 f-ps f-ch syn-wi f-q9
    ax-1 lem-syl f-q9 f-ps f-ch ax-2 lem-syl lem-mpd $.
$}

$( Reductio: `( ph -> ~ ph ) -> ~ ph`.                                      $)
lem-pm201 $p |- ( ( ph -> ~ ph ) -> ~ ph ) $=
  f-ph f-ph f-ph syn-wn syn-wi f-ph syn-wn syn-wi f-ph f-ph f-ph syn-wn
  syn-wi f-ph syn-wi f-ph f-ph syn-wn syn-wi f-ph syn-wn syn-wi f-ph
  f-ph f-ph syn-wn syn-wi ax-1 f-ph f-ph syn-wn syn-wi f-ph f-ph syn-wn
  syn-wi syn-wi f-ph f-ph syn-wn syn-wi f-ph syn-wi f-ph f-ph syn-wn
  syn-wi f-ph syn-wn syn-wi syn-wi f-ph f-ph syn-wn syn-wi lem-id f-ph
  f-ph syn-wn syn-wi f-ph f-ph syn-wn ax-2 ax-mp lem-syl f-ph syn-wn
  f-ph f-ph syn-wn syn-wi ax-1 lem-cases $.

$( P11c: a damaged frame with a valid frame after it is neither a torn tail nor a committed $)
$( unlink, so open refuses and writes nothing.                              $)
${
  thm-wal-interior-corrupt-zero-mutation.1 $e |- ( q0 -> ~ q1 ) $.
  thm-wal-interior-corrupt-zero-mutation.2 $e |- ( q0 -> ~ q2 ) $.
  thm-wal-interior-corrupt-zero-mutation.3 $e |- ( q3 -> ( q1 \/ q2 ) ) $.
  thm-wal-interior-corrupt-zero-mutation.4 $e |- ( q0 -> q4 ) $.
  thm-wal-interior-corrupt-zero-mutation $p |- ( q0 -> ( q4 /\ ~ q3 ) ) $=
    f-q0 f-q4 f-q3 syn-wn thm-wal-interior-corrupt-zero-mutation.4 f-q0
    f-q3 f-q3 syn-wn syn-wi f-q3 syn-wn f-q0 f-q1 f-q2 syn-wo f-q3 syn-wn
    f-q3 f-q3 f-q1 f-q2 syn-wo syn-wi f-q0 f-q3 f-q1 f-q2 syn-wo syn-wi
    syn-wi thm-wal-interior-corrupt-zero-mutation.3 f-q3 f-q1 f-q2 syn-wo
    syn-wi f-q0 ax-1 ax-mp f-q0 f-q2 f-q3 syn-wn syn-wi f-q1 f-q2 syn-wo
    f-q3 syn-wn syn-wi f-q0 f-q2 syn-wn f-q2 f-q3 syn-wn syn-wi
    thm-wal-interior-corrupt-zero-mutation.2 f-q2 f-q3 syn-wn lem-notg
    lem-syl f-q0 f-q1 f-q3 syn-wn syn-wi f-q2 f-q3 syn-wn syn-wi f-q1 f-q2
    syn-wo f-q3 syn-wn syn-wi syn-wi f-q0 f-q1 syn-wn f-q1 f-q3 syn-wn
    syn-wi thm-wal-interior-corrupt-zero-mutation.1 f-q1 f-q3 syn-wn
    lem-notg lem-syl f-q1 f-q3 syn-wn syn-wi f-q2 f-q3 syn-wn syn-wi f-q1
    f-q2 syn-wo f-q3 syn-wn syn-wi syn-wi syn-wi f-q0 f-q1 f-q3 syn-wn
    syn-wi f-q2 f-q3 syn-wn syn-wi f-q1 f-q2 syn-wo f-q3 syn-wn syn-wi
    syn-wi syn-wi syn-wi f-q1 f-q2 f-q3 syn-wn ax-or-e f-q1 f-q3 syn-wn
    syn-wi f-q2 f-q3 syn-wn syn-wi f-q1 f-q2 syn-wo f-q3 syn-wn syn-wi
    syn-wi syn-wi f-q0 ax-1 ax-mp lem-mpd lem-mpd lem-syld f-q3 lem-pm201
    lem-syl lem-jca $.
$}

$( --- 13. P12: Horizon-Bounded Commit GC Reachability ---                  $)
$( P12 base case: with H >= 1 the tip of a live head is marked at distance 0 < H + 1. $)
${
  thm-horizon-head-base.1 $e |- ( 0n lt nh ) $.
  thm-horizon-head-base.2 $e |- ( q0 -> q1 ) $.
  thm-horizon-head-base $p |- ( q0 -> ( q1 /\ ( 0n lt suc nh ) ) ) $=
    f-q0 f-q1 syn-n0 f-nh syn-suc syn-wlt thm-horizon-head-base.2 syn-n0
    f-nh syn-suc syn-wlt f-q0 syn-n0 f-nh syn-suc syn-wlt syn-wi f-nh f-nh
    syn-suc syn-wlt syn-n0 f-nh syn-suc syn-wlt f-nh ax-lt-suc syn-n0 f-nh
    syn-wlt f-nh f-nh syn-suc syn-wlt syn-n0 f-nh syn-suc syn-wlt syn-wi
    thm-horizon-head-base.1 syn-n0 f-nh f-nh syn-suc ax-lt-trans ax-mp
    ax-mp syn-n0 f-nh syn-suc syn-wlt f-q0 ax-1 ax-mp lem-jca $.
$}

$( P12 induction step: a parent of a commit marked at distance d < H is marked, and its $)
$( distance d + 1 is again < H + 1. With the base case this covers every distance <= H. $)
${
  thm-horizon-parent-step.1 $e |- ( ( q0 /\ ( q1 /\ ( nd lt nh ) ) ) -> q2 ) $.
  thm-horizon-parent-step $p |- ( ( q0 /\ ( q1 /\ ( nd lt nh ) ) ) -> ( q2 /\ ( suc nd lt suc nh ) ) ) $=
    f-q0 f-q1 f-nd f-nh syn-wlt syn-wa syn-wa f-q2 f-nd syn-suc f-nh
    syn-suc syn-wlt thm-horizon-parent-step.1 f-q0 f-q1 f-nd f-nh syn-wlt
    syn-wa syn-wa f-nd f-nh syn-wlt f-nd syn-suc f-nh syn-suc syn-wlt f-q0
    f-q1 f-nd f-nh syn-wlt syn-wa syn-wa f-q1 f-nd f-nh syn-wlt syn-wa
    f-nd f-nh syn-wlt f-q0 f-q1 f-nd f-nh syn-wlt syn-wa syn-wa f-q0 f-q1
    f-nd f-nh syn-wlt syn-wa syn-wa f-q1 f-nd f-nh syn-wlt syn-wa f-q0
    f-q1 f-nd f-nh syn-wlt syn-wa syn-wa lem-id f-q0 f-q1 f-nd f-nh
    syn-wlt syn-wa ax-and-er lem-syl f-q1 f-nd f-nh syn-wlt ax-and-er
    lem-syl f-nd f-nh ax-lt-suc-mono lem-syl lem-jca $.
$}

$( P12a: a marked commit keeps itself (q7), its tree (q8), every tree or blob entry (q9), $)
$( every gitlink target (q10) and that target's tree (q11). Marks imply not reclaimed. $)
$( Deeper subtrees repeat the entry step.                                   $)
${
  thm-horizon-commit-closure.1 $e |- ( q0 -> q1 ) $.
  thm-horizon-commit-closure.2 $e |- ( ( q1 /\ q2 ) -> q3 ) $.
  thm-horizon-commit-closure.3 $e |- ( ( q1 /\ q4 ) -> q5 ) $.
  thm-horizon-commit-closure.4 $e |- ( q5 -> q6 ) $.
  thm-horizon-commit-closure.5 $e |- ( q0 -> q7 ) $.
  thm-horizon-commit-closure.6 $e |- ( q1 -> q8 ) $.
  thm-horizon-commit-closure.7 $e |- ( q3 -> q9 ) $.
  thm-horizon-commit-closure.8 $e |- ( q5 -> q10 ) $.
  thm-horizon-commit-closure.9 $e |- ( q6 -> q11 ) $.
  thm-horizon-commit-closure $p |- ( q0 -> ( q7 /\ ( q8 /\ ( ( q2 -> q9 ) /\ ( ( q4 -> q10 ) /\ ( q4 -> q11 ) ) ) ) ) ) $=
    f-q0 f-q7 f-q8 f-q2 f-q9 syn-wi f-q4 f-q10 syn-wi f-q4 f-q11 syn-wi
    syn-wa syn-wa syn-wa f-q0 f-q0 f-q7 f-q0 lem-id
    thm-horizon-commit-closure.5 lem-syl f-q0 f-q8 f-q2 f-q9 syn-wi f-q4
    f-q10 syn-wi f-q4 f-q11 syn-wi syn-wa syn-wa f-q0 f-q1 f-q8
    thm-horizon-commit-closure.1 thm-horizon-commit-closure.6 lem-syl f-q0
    f-q2 f-q9 syn-wi f-q4 f-q10 syn-wi f-q4 f-q11 syn-wi syn-wa f-q0 f-q3
    f-q9 f-q2 f-q0 f-q1 f-q2 f-q3 syn-wi thm-horizon-commit-closure.1 f-q1
    f-q1 f-q2 syn-wa f-q3 f-q2 f-q1 f-q2 ax-and-pr f-q1 f-q2 syn-wa f-q3
    syn-wi f-q1 f-q1 f-q2 syn-wa f-q3 syn-wi syn-wi
    thm-horizon-commit-closure.2 f-q1 f-q2 syn-wa f-q3 syn-wi f-q1 ax-1
    ax-mp lem-syld lem-syl f-q3 f-q9 syn-wi f-q0 f-q3 f-q9 syn-wi syn-wi
    thm-horizon-commit-closure.7 f-q3 f-q9 syn-wi f-q0 ax-1 ax-mp lem-syld
    f-q0 f-q4 f-q10 syn-wi f-q4 f-q11 syn-wi f-q0 f-q5 f-q10 f-q4 f-q0
    f-q1 f-q4 f-q5 syn-wi thm-horizon-commit-closure.1 f-q1 f-q1 f-q4
    syn-wa f-q5 f-q4 f-q1 f-q4 ax-and-pr f-q1 f-q4 syn-wa f-q5 syn-wi f-q1
    f-q1 f-q4 syn-wa f-q5 syn-wi syn-wi thm-horizon-commit-closure.3 f-q1
    f-q4 syn-wa f-q5 syn-wi f-q1 ax-1 ax-mp lem-syld lem-syl f-q5 f-q10
    syn-wi f-q0 f-q5 f-q10 syn-wi syn-wi thm-horizon-commit-closure.8 f-q5
    f-q10 syn-wi f-q0 ax-1 ax-mp lem-syld f-q0 f-q6 f-q11 f-q4 f-q0 f-q5
    f-q6 f-q4 f-q0 f-q1 f-q4 f-q5 syn-wi thm-horizon-commit-closure.1 f-q1
    f-q1 f-q4 syn-wa f-q5 f-q4 f-q1 f-q4 ax-and-pr f-q1 f-q4 syn-wa f-q5
    syn-wi f-q1 f-q1 f-q4 syn-wa f-q5 syn-wi syn-wi
    thm-horizon-commit-closure.3 f-q1 f-q4 syn-wa f-q5 syn-wi f-q1 ax-1
    ax-mp lem-syld lem-syl f-q5 f-q6 syn-wi f-q0 f-q5 f-q6 syn-wi syn-wi
    thm-horizon-commit-closure.4 f-q5 f-q6 syn-wi f-q0 ax-1 ax-mp lem-syld
    f-q6 f-q11 syn-wi f-q0 f-q6 f-q11 syn-wi syn-wi
    thm-horizon-commit-closure.9 f-q6 f-q11 syn-wi f-q0 ax-1 ax-mp
    lem-syld lem-jca lem-jca lem-jca lem-jca $.
$}

$( P12b: a tag-pinned or mount-pinned root is retained. No distance or age appears, so the $)
$( horizon cannot drop it.                                                  $)
${
  thm-horizon-pin-exempt.1 $e |- ( q0 -> q2 ) $.
  thm-horizon-pin-exempt.2 $e |- ( q1 -> q2 ) $.
  thm-horizon-pin-exempt.3 $e |- ( q2 -> ~ q3 ) $.
  thm-horizon-pin-exempt $p |- ( ( q0 \/ q1 ) -> ~ q3 ) $=
    f-q0 f-q1 syn-wo f-q2 f-q3 syn-wn f-q1 f-q2 syn-wi f-q0 f-q1 syn-wo
    f-q2 syn-wi thm-horizon-pin-exempt.2 f-q0 f-q2 syn-wi f-q1 f-q2 syn-wi
    f-q0 f-q1 syn-wo f-q2 syn-wi syn-wi thm-horizon-pin-exempt.1 f-q0 f-q1
    f-q2 ax-or-e ax-mp ax-mp thm-horizon-pin-exempt.3 lem-syl $.
$}

$( P12c: ghost-base edges carry retention along a physical delta chain (two links shown; $)
$( each further link is the same step), so no base needed for decoding is reclaimed. $)
${
  thm-horizon-delta-base-chain.1 $e |- ( ( q0 /\ q1 ) -> q2 ) $.
  thm-horizon-delta-base-chain.2 $e |- ( q2 -> ~ q3 ) $.
  thm-horizon-delta-base-chain.3 $e |- ( ( q2 /\ q4 ) -> q5 ) $.
  thm-horizon-delta-base-chain.4 $e |- ( q5 -> ~ q6 ) $.
  thm-horizon-delta-base-chain $p |- ( ( q0 /\ ( q1 /\ q4 ) ) -> ( q2 /\ ( ~ q3 /\ ( q5 /\ ~ q6 ) ) ) ) $=
    f-q0 f-q1 f-q4 syn-wa syn-wa f-q2 f-q3 syn-wn f-q5 f-q6 syn-wn syn-wa
    syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 syn-wa f-q2 f-q0 f-q1
    f-q4 syn-wa syn-wa f-q0 f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1
    f-q4 syn-wa syn-wa f-q0 f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1
    f-q4 syn-wa ax-and-el lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4
    syn-wa f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa
    f-q1 f-q4 syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4
    syn-wa ax-and-er lem-syl f-q1 f-q4 ax-and-el lem-syl lem-jca
    thm-horizon-delta-base-chain.1 lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa
    f-q3 syn-wn f-q5 f-q6 syn-wn syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q2
    f-q3 syn-wn f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 syn-wa f-q2 f-q0
    f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0
    f-q1 f-q4 syn-wa syn-wa f-q0 f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0
    f-q1 f-q4 syn-wa ax-and-el lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa f-q1
    f-q4 syn-wa f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa
    syn-wa f-q1 f-q4 syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1
    f-q4 syn-wa ax-and-er lem-syl f-q1 f-q4 ax-and-el lem-syl lem-jca
    thm-horizon-delta-base-chain.1 lem-syl thm-horizon-delta-base-chain.2
    lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa f-q5 f-q6 syn-wn f-q0 f-q1 f-q4
    syn-wa syn-wa f-q2 f-q4 syn-wa f-q5 f-q0 f-q1 f-q4 syn-wa syn-wa f-q2
    f-q4 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 syn-wa f-q2 f-q0 f-q1 f-q4
    syn-wa syn-wa f-q0 f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4
    syn-wa syn-wa f-q0 f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4
    syn-wa ax-and-el lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4 syn-wa
    f-q1 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q1
    f-q4 syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4 syn-wa
    ax-and-er lem-syl f-q1 f-q4 ax-and-el lem-syl lem-jca
    thm-horizon-delta-base-chain.1 lem-syl f-q0 f-q1 f-q4 syn-wa syn-wa
    f-q1 f-q4 syn-wa f-q4 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4
    syn-wa syn-wa f-q1 f-q4 syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa lem-id
    f-q0 f-q1 f-q4 syn-wa ax-and-er lem-syl f-q1 f-q4 ax-and-er lem-syl
    lem-jca thm-horizon-delta-base-chain.3 lem-syl f-q0 f-q1 f-q4 syn-wa
    syn-wa f-q5 f-q6 syn-wn f-q0 f-q1 f-q4 syn-wa syn-wa f-q2 f-q4 syn-wa
    f-q5 f-q0 f-q1 f-q4 syn-wa syn-wa f-q2 f-q4 f-q0 f-q1 f-q4 syn-wa
    syn-wa f-q0 f-q1 syn-wa f-q2 f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1
    f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q0 f-q0
    f-q1 f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4 syn-wa ax-and-el lem-syl
    f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4 syn-wa f-q1 f-q0 f-q1 f-q4
    syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4 syn-wa f-q0 f-q1
    f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4 syn-wa ax-and-er lem-syl f-q1
    f-q4 ax-and-el lem-syl lem-jca thm-horizon-delta-base-chain.1 lem-syl
    f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4 syn-wa f-q4 f-q0 f-q1 f-q4
    syn-wa syn-wa f-q0 f-q1 f-q4 syn-wa syn-wa f-q1 f-q4 syn-wa f-q0 f-q1
    f-q4 syn-wa syn-wa lem-id f-q0 f-q1 f-q4 syn-wa ax-and-er lem-syl f-q1
    f-q4 ax-and-er lem-syl lem-jca thm-horizon-delta-base-chain.3 lem-syl
    thm-horizon-delta-base-chain.4 lem-syl lem-jca lem-jca lem-jca $.
$}

$( --- 14. P13: 64-Frame SACK Window & Cornet Epoch Preemption ---          $)
$( Swap two antecedents.                                                    $)
${
  lem-com12.1            $e |- ( ph -> ( ps -> ch ) ) $.
  lem-com12 $p |- ( ps -> ( ph -> ch ) ) $=
    f-ps f-ph f-ps syn-wi f-ph f-ch syn-wi f-ps f-ph ax-1 f-ph f-ps f-ch
    syn-wi syn-wi f-ph f-ps syn-wi f-ph f-ch syn-wi syn-wi lem-com12.1
    f-ph f-ps f-ch ax-2 ax-mp lem-syl $.
$}

$( P13a: a frame is applied only when its sequence equals `next`. Once `next` is at or past $)
$( s + 1, no duplicate, retransmission or reordering of s is applied again. $)
${
  thm-sack-at-most-once.1 $e |- ( q0 -> ( ns =n nn ) ) $.
  thm-sack-at-most-once $p |- ( ( ( suc ns =n nn ) \/ ( suc ns lt nn ) ) -> ~ q0 ) $=
    f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo f-ns f-nn
    syn-neqw syn-wn f-q0 syn-wn f-ns syn-suc f-nn syn-neqw f-ns syn-suc
    f-nn syn-wlt syn-wo f-ns f-nn syn-wlt f-ns f-nn syn-neqw syn-wn f-ns
    syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt f-ns f-nn syn-wlt f-ns
    syn-suc f-nn syn-neqw f-ns f-ns syn-suc syn-wlt f-ns f-nn syn-wlt f-ns
    f-ns syn-suc syn-wlt f-ns syn-suc f-nn syn-neqw f-ns f-ns syn-suc
    syn-wlt syn-wi f-ns ax-lt-suc f-ns f-ns syn-suc syn-wlt f-ns syn-suc
    f-nn syn-neqw ax-1 ax-mp f-ns f-ns syn-suc f-nn ax-lt-cong-r lem-mpd
    f-ns f-ns syn-suc syn-wlt f-ns syn-suc f-nn syn-wlt f-ns f-nn syn-wlt
    syn-wi f-ns ax-lt-suc f-ns f-ns syn-suc f-nn ax-lt-trans ax-mp lem-jao
    f-ns f-nn syn-wlt f-ns f-nn syn-neqw f-ns f-nn syn-neqw syn-wn syn-wi
    f-ns f-nn syn-neqw syn-wn f-ns f-nn syn-wlt f-nn f-nn syn-wlt f-ns
    f-nn syn-neqw syn-wn f-ns f-nn syn-neqw f-ns f-nn syn-neqw f-ns f-nn
    syn-wlt f-nn f-nn syn-wlt f-ns f-nn f-nn ax-lt-cong-l lem-com12 f-nn
    f-nn syn-wlt f-ns f-nn syn-neqw syn-wn syn-wi f-ns f-nn syn-wlt f-nn
    f-nn syn-wlt f-ns f-nn syn-neqw syn-wn syn-wi syn-wi f-nn f-nn syn-wlt
    syn-wn f-nn f-nn syn-wlt f-ns f-nn syn-neqw syn-wn syn-wi f-nn
    ax-lt-irr f-nn f-nn syn-wlt f-ns f-nn syn-neqw syn-wn lem-notg ax-mp
    f-nn f-nn syn-wlt f-ns f-nn syn-neqw syn-wn syn-wi f-ns f-nn syn-wlt
    ax-1 ax-mp lem-syld f-ns f-nn syn-neqw lem-pm201 lem-syl lem-syl f-q0
    f-ns f-nn syn-neqw thm-sack-at-most-once.1 lem-con3 lem-syl $.
$}

$( P13b induction step: under any datagram event `next` stays or grows by one, so `applied $)
$( s implies next >= s + 1` is preserved (q0 = an event happened).          $)
${
  thm-sack-delivery-monotone.1 $e |- ( q0 -> ( ( nm =n nn ) \/ ( nm =n suc nn ) ) ) $.
  thm-sack-delivery-monotone $p |- ( q0 -> ( ( ( suc ns =n nn ) \/ ( suc ns lt nn ) ) -> ( ( suc ns =n nm ) \/ ( suc ns lt nm ) ) ) ) $=
    f-q0 f-nm f-nn syn-neqw f-nm f-nn syn-suc syn-neqw syn-wo f-ns syn-suc
    f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    thm-sack-delivery-monotone.1 f-nm f-nn syn-neqw f-nm f-nn syn-suc
    syn-neqw f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-nm f-nn syn-neqw f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo f-ns syn-suc f-nn syn-wlt f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-wlt ax-and-pr f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc
    f-nm syn-wlt syn-wo syn-wi f-nm f-nn syn-neqw f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc
    f-nm syn-wlt syn-wo syn-wi syn-wi f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-wlt syn-wa f-ns syn-suc f-nm syn-wlt f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-wlt syn-wa f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-wlt
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-nm f-nn syn-neqw
    f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nn syn-wlt f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa lem-id f-nm f-nn syn-neqw
    f-ns syn-suc f-nn syn-wlt ax-and-er lem-syl f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa f-nn f-nm syn-neqw f-ns syn-suc f-nn
    syn-wlt f-ns syn-suc f-nm syn-wlt syn-wi f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa f-nm f-nn syn-neqw f-nn f-nm syn-neqw f-nm
    f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa f-nm f-nn syn-neqw f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wa lem-id f-nm f-nn syn-neqw f-ns syn-suc
    f-nn syn-wlt ax-and-el lem-syl f-nm f-nn ax-neq-sym lem-syl f-ns
    syn-suc f-nn f-nm ax-lt-cong-r lem-syl lem-mpd f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt ax-or-ir lem-syl f-nm f-nn syn-neqw
    f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo syn-wi f-nm f-nn syn-neqw ax-1 ax-mp
    lem-syld f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw f-ns syn-suc
    f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc
    f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt
    syn-wo syn-wi f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt
    syn-wo f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi syn-wi f-nm f-nn syn-neqw f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-neqw syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt
    syn-wo f-ns syn-suc f-nn syn-neqw f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-neqw ax-and-pr f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-nm f-nn syn-neqw f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-neqw syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt
    syn-wo syn-wi syn-wi f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo f-nm f-nn syn-neqw f-ns syn-suc f-nn
    syn-neqw syn-wa f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nm syn-neqw
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-ns syn-suc f-nn syn-neqw
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa lem-id f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-neqw ax-and-er lem-syl f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nn f-nm syn-neqw f-ns
    syn-suc f-nn syn-neqw f-ns syn-suc f-nm syn-neqw syn-wi f-nm f-nn
    syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nm f-nn syn-neqw f-nn
    f-nm syn-neqw f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nm f-nn
    syn-neqw f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa lem-id
    f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw ax-and-el lem-syl f-nm
    f-nn ax-neq-sym lem-syl f-ns syn-suc f-nn syn-neqw f-nn f-nm syn-neqw
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nn f-nm ax-neq-trans
    lem-com12 lem-syl lem-mpd f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm
    syn-wlt ax-or-il lem-syl f-nm f-nn syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-nm f-nn syn-neqw ax-1 ax-mp lem-syld f-ns syn-suc f-nn
    syn-neqw f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw f-ns syn-suc
    f-nm syn-wlt syn-wo syn-wi syn-wi syn-wi f-nm f-nn syn-neqw f-ns
    syn-suc f-nn syn-neqw f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm
    syn-wlt syn-wo syn-wi f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo syn-wi syn-wi syn-wi syn-wi f-ns
    syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo ax-or-e f-ns syn-suc f-nn
    syn-neqw f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw f-ns syn-suc
    f-nm syn-wlt syn-wo syn-wi syn-wi syn-wi f-nm f-nn syn-neqw ax-1 ax-mp
    lem-mpd lem-mpd f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo f-ns
    syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-nm
    f-nn syn-suc syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn
    syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt
    syn-wo f-ns syn-suc f-nn syn-wlt f-nm f-nn syn-suc syn-neqw f-ns
    syn-suc f-nn syn-wlt ax-and-pr f-nm f-nn syn-suc syn-neqw f-ns syn-suc
    f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm
    syn-wlt syn-wo syn-wi f-nm f-nn syn-suc syn-neqw f-nm f-nn syn-suc
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo syn-wi syn-wi f-nm f-nn syn-suc
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-wlt
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo f-nm f-nn
    syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nn
    syn-suc syn-wlt f-ns syn-suc f-nm syn-wlt f-nm f-nn syn-suc syn-neqw
    f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nn syn-wlt f-ns
    syn-suc f-nn syn-suc syn-wlt f-nm f-nn syn-suc syn-neqw f-ns syn-suc
    f-nn syn-wlt syn-wa f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn
    syn-wlt syn-wa f-ns syn-suc f-nn syn-wlt f-nm f-nn syn-suc syn-neqw
    f-ns syn-suc f-nn syn-wlt syn-wa lem-id f-nm f-nn syn-suc syn-neqw
    f-ns syn-suc f-nn syn-wlt ax-and-er lem-syl f-ns syn-suc f-nn syn-wlt
    f-nn f-nn syn-suc syn-wlt f-ns syn-suc f-nn syn-suc syn-wlt f-nn f-nn
    syn-suc syn-wlt f-ns syn-suc f-nn syn-wlt f-nn f-nn syn-suc syn-wlt
    syn-wi f-nn ax-lt-suc f-nn f-nn syn-suc syn-wlt f-ns syn-suc f-nn
    syn-wlt ax-1 ax-mp f-ns syn-suc f-nn f-nn syn-suc ax-lt-trans lem-mpd
    lem-syl f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa
    f-nn syn-suc f-nm syn-neqw f-ns syn-suc f-nn syn-suc syn-wlt f-ns
    syn-suc f-nm syn-wlt syn-wi f-nm f-nn syn-suc syn-neqw f-ns syn-suc
    f-nn syn-wlt syn-wa f-nm f-nn syn-suc syn-neqw f-nn syn-suc f-nm
    syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa
    f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-nm f-nn
    syn-suc syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt
    syn-wa lem-id f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-wlt
    ax-and-el lem-syl f-nm f-nn syn-suc ax-neq-sym lem-syl f-ns syn-suc
    f-nn syn-suc f-nm ax-lt-cong-r lem-syl lem-mpd f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt ax-or-ir lem-syl f-nm f-nn syn-suc
    syn-neqw f-ns syn-suc f-nn syn-wlt syn-wa f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-nm f-nn syn-suc syn-neqw
    ax-1 ax-mp lem-syld f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn
    syn-neqw f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw f-ns syn-suc
    f-nm syn-wlt syn-wo syn-wi syn-wi f-nm f-nn syn-suc syn-neqw f-nm f-nn
    syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo f-ns syn-suc f-nn syn-neqw
    f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw ax-and-pr f-nm
    f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-ns syn-suc
    f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-nm f-nn
    syn-suc syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi syn-wi f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nm syn-wlt f-ns syn-suc f-nm syn-neqw f-ns
    syn-suc f-nm syn-wlt syn-wo f-nm f-nn syn-suc syn-neqw f-ns syn-suc
    f-nn syn-neqw syn-wa f-ns syn-suc f-nn syn-suc syn-wlt f-ns syn-suc
    f-nm syn-wlt f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-suc syn-wlt
    f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nm f-nn
    syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-ns syn-suc f-nn
    syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa
    lem-id f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw ax-and-er
    lem-syl f-ns syn-suc f-nn syn-neqw f-nn f-nn syn-suc syn-wlt f-ns
    syn-suc f-nn syn-suc syn-wlt f-nn f-nn syn-suc syn-wlt f-ns syn-suc
    f-nn syn-neqw f-nn f-nn syn-suc syn-wlt syn-wi f-nn ax-lt-suc f-nn
    f-nn syn-suc syn-wlt f-ns syn-suc f-nn syn-neqw ax-1 ax-mp f-ns
    syn-suc f-nn syn-neqw f-nn f-ns syn-suc syn-neqw f-nn f-nn syn-suc
    syn-wlt f-ns syn-suc f-nn syn-suc syn-wlt syn-wi f-ns syn-suc f-nn
    ax-neq-sym f-nn f-ns syn-suc f-nn syn-suc ax-lt-cong-l lem-syl lem-mpd
    lem-syl f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa
    f-nn syn-suc f-nm syn-neqw f-ns syn-suc f-nn syn-suc syn-wlt f-ns
    syn-suc f-nm syn-wlt syn-wi f-nm f-nn syn-suc syn-neqw f-ns syn-suc
    f-nn syn-neqw syn-wa f-nm f-nn syn-suc syn-neqw f-nn syn-suc f-nm
    syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa
    f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-nm f-nn
    syn-suc syn-neqw f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    syn-wa lem-id f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    ax-and-el lem-syl f-nm f-nn syn-suc ax-neq-sym lem-syl f-ns syn-suc
    f-nn syn-suc f-nm ax-lt-cong-r lem-syl lem-mpd f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt ax-or-ir lem-syl f-nm f-nn syn-suc
    syn-neqw f-ns syn-suc f-nn syn-neqw syn-wa f-ns syn-suc f-nm syn-neqw
    f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-nm f-nn syn-suc syn-neqw
    ax-1 ax-mp lem-syld f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn
    syn-wlt f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    syn-wi syn-wi f-nm f-nn syn-suc syn-neqw f-ns syn-suc f-nn syn-neqw
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    f-ns syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm
    syn-wlt syn-wo syn-wi f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn
    syn-wlt syn-wo f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt
    syn-wo syn-wi syn-wi syn-wi syn-wi f-ns syn-suc f-nn syn-neqw f-ns
    syn-suc f-nn syn-wlt f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm
    syn-wlt syn-wo ax-or-e f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nm
    syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi f-ns syn-suc f-nn
    syn-wlt f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo
    syn-wi f-ns syn-suc f-nn syn-neqw f-ns syn-suc f-nn syn-wlt syn-wo
    f-ns syn-suc f-nm syn-neqw f-ns syn-suc f-nm syn-wlt syn-wo syn-wi
    syn-wi syn-wi f-nm f-nn syn-suc syn-neqw ax-1 ax-mp lem-mpd lem-mpd
    lem-jao lem-syl $.
$}

$( P13c: once the lease epoch passes e (e < active) no frame of epoch e commits or stays in $)
$( reassembly, and a further preemption keeps it stale. Epochs are unbounded here; the $)
$( engine's counter is u16, so this assumes fewer than 65,535 re-leases per grant. $)
${
  thm-cornet-stale-epoch-fenced.1 $e |- ( q0 -> ( ne =n na ) ) $.
  thm-cornet-stale-epoch-fenced.2 $e |- ( q1 -> ( ne =n na ) ) $.
  thm-cornet-stale-epoch-fenced $p |- ( ( ne lt na ) -> ( ~ q0 /\ ( ~ q1 /\ ( ne lt suc na ) ) ) ) $=
    f-ne f-na syn-wlt f-q0 syn-wn f-q1 syn-wn f-ne f-na syn-suc syn-wlt
    syn-wa f-ne f-na syn-wlt f-ne f-na syn-neqw syn-wn f-q0 syn-wn f-ne
    f-na syn-wlt f-ne f-na syn-neqw f-ne f-na syn-neqw syn-wn syn-wi f-ne
    f-na syn-neqw syn-wn f-ne f-na syn-wlt f-na f-na syn-wlt f-ne f-na
    syn-neqw syn-wn f-ne f-na syn-neqw f-ne f-na syn-neqw f-ne f-na
    syn-wlt f-na f-na syn-wlt f-ne f-na f-na ax-lt-cong-l lem-com12 f-na
    f-na syn-wlt f-ne f-na syn-neqw syn-wn syn-wi f-ne f-na syn-wlt f-na
    f-na syn-wlt f-ne f-na syn-neqw syn-wn syn-wi syn-wi f-na f-na syn-wlt
    syn-wn f-na f-na syn-wlt f-ne f-na syn-neqw syn-wn syn-wi f-na
    ax-lt-irr f-na f-na syn-wlt f-ne f-na syn-neqw syn-wn lem-notg ax-mp
    f-na f-na syn-wlt f-ne f-na syn-neqw syn-wn syn-wi f-ne f-na syn-wlt
    ax-1 ax-mp lem-syld f-ne f-na syn-neqw lem-pm201 lem-syl f-q0 f-ne
    f-na syn-neqw thm-cornet-stale-epoch-fenced.1 lem-con3 lem-syl f-ne
    f-na syn-wlt f-q1 syn-wn f-ne f-na syn-suc syn-wlt f-ne f-na syn-wlt
    f-ne f-na syn-neqw syn-wn f-q1 syn-wn f-ne f-na syn-wlt f-ne f-na
    syn-neqw f-ne f-na syn-neqw syn-wn syn-wi f-ne f-na syn-neqw syn-wn
    f-ne f-na syn-wlt f-na f-na syn-wlt f-ne f-na syn-neqw syn-wn f-ne
    f-na syn-neqw f-ne f-na syn-neqw f-ne f-na syn-wlt f-na f-na syn-wlt
    f-ne f-na f-na ax-lt-cong-l lem-com12 f-na f-na syn-wlt f-ne f-na
    syn-neqw syn-wn syn-wi f-ne f-na syn-wlt f-na f-na syn-wlt f-ne f-na
    syn-neqw syn-wn syn-wi syn-wi f-na f-na syn-wlt syn-wn f-na f-na
    syn-wlt f-ne f-na syn-neqw syn-wn syn-wi f-na ax-lt-irr f-na f-na
    syn-wlt f-ne f-na syn-neqw syn-wn lem-notg ax-mp f-na f-na syn-wlt
    f-ne f-na syn-neqw syn-wn syn-wi f-ne f-na syn-wlt ax-1 ax-mp lem-syld
    f-ne f-na syn-neqw lem-pm201 lem-syl f-q1 f-ne f-na syn-neqw
    thm-cornet-stale-epoch-fenced.2 lem-con3 lem-syl f-na f-na syn-suc
    syn-wlt f-ne f-na syn-wlt f-ne f-na syn-suc syn-wlt syn-wi f-na
    ax-lt-suc f-ne f-na syn-wlt f-na f-na syn-suc syn-wlt f-ne f-na
    syn-suc syn-wlt f-ne f-na f-na syn-suc ax-lt-trans lem-com12 ax-mp
    lem-jca lem-jca $.
$}

$( P13d: two relay hops `(u + d + s, v - d - s)` keep the content sum `u + v` that carries $)
$( the sequence number and that the ticket MAC covers (any commutative ring, so mod 83). $)
thm-sack-relay-content-invariant $p |- ( ( ( ( u + d ) + s ) + ( ( v - d ) - s ) ) = ( u + v ) ) $=
  f-u f-d syn-add f-s syn-add f-v f-d syn-sub f-s syn-sub syn-add f-u
  f-v syn-add f-u f-v syn-add f-u f-d syn-add f-s syn-add f-v f-d
  syn-sub f-s syn-sub syn-add f-d f-s f-u syn-add syn-add f-d syn-neg
  f-s syn-neg f-v syn-add syn-add syn-add f-u f-v syn-add f-u f-d
  syn-add f-s syn-add f-d f-s f-u syn-add syn-add f-v f-d syn-sub f-s
  syn-sub f-d syn-neg f-s syn-neg f-v syn-add syn-add f-u f-d syn-add
  f-s syn-add f-d f-u syn-add f-s syn-add f-d f-s f-u syn-add syn-add
  f-u f-d syn-add f-d f-u syn-add f-s f-s f-u f-d syn-add f-u f-d
  syn-add f-d f-u syn-add f-u f-u f-d f-d f-u ax-eq-refl f-d ax-eq-refl
  ax-add-cong f-u f-d ax-add-comm lem-eq-trans f-s ax-eq-refl
  ax-add-cong f-d f-u syn-add f-s syn-add f-d f-s f-u syn-add syn-add
  f-d f-s f-u syn-add syn-add f-d f-u syn-add f-s syn-add f-d f-u f-s
  syn-add syn-add f-d f-s f-u syn-add syn-add f-d f-u f-s ax-add-assoc
  f-d f-d f-u f-s syn-add f-s f-u syn-add f-d ax-eq-refl f-u f-s
  ax-add-comm ax-add-cong lem-eq-trans f-d f-s f-u syn-add syn-add
  ax-eq-refl lem-eq-trans lem-eq-trans f-v f-d syn-sub f-s syn-sub f-d
  syn-neg f-v syn-add f-s syn-neg syn-add f-d syn-neg f-s syn-neg f-v
  syn-add syn-add f-v f-d syn-sub f-s syn-sub f-v f-d syn-sub f-s
  syn-neg syn-add f-d syn-neg f-v syn-add f-s syn-neg syn-add f-v f-d
  syn-sub f-s df-sub f-v f-d syn-sub f-d syn-neg f-v syn-add f-s syn-neg
  f-s syn-neg f-v f-d syn-sub f-v f-d syn-neg syn-add f-d syn-neg f-v
  syn-add f-v f-d syn-sub f-v f-d syn-neg syn-add f-v f-d syn-neg
  syn-add f-v f-d df-sub f-v f-v f-d syn-neg f-d syn-neg f-v ax-eq-refl
  f-d syn-neg f-d syn-neg f-d syn-neg f-d f-d f-d ax-eq-refl ax-neg-cong
  f-d syn-neg ax-eq-refl lem-eq-trans ax-add-cong lem-eq-trans f-v f-d
  syn-neg ax-add-comm lem-eq-trans f-s syn-neg f-s syn-neg f-s syn-neg
  f-s f-s f-s ax-eq-refl ax-neg-cong f-s syn-neg ax-eq-refl lem-eq-trans
  ax-add-cong lem-eq-trans f-d syn-neg f-v syn-add f-s syn-neg syn-add
  f-d syn-neg f-s syn-neg f-v syn-add syn-add f-d syn-neg f-s syn-neg
  f-v syn-add syn-add f-d syn-neg f-v syn-add f-s syn-neg syn-add f-d
  syn-neg f-v f-s syn-neg syn-add syn-add f-d syn-neg f-s syn-neg f-v
  syn-add syn-add f-d syn-neg f-v f-s syn-neg ax-add-assoc f-d syn-neg
  f-d syn-neg f-v f-s syn-neg syn-add f-s syn-neg f-v syn-add f-d
  syn-neg ax-eq-refl f-v f-s syn-neg ax-add-comm ax-add-cong
  lem-eq-trans f-d syn-neg f-s syn-neg f-v syn-add syn-add ax-eq-refl
  lem-eq-trans lem-eq-trans ax-add-cong f-d f-s f-u syn-add syn-add f-d
  syn-neg f-s syn-neg f-v syn-add syn-add syn-add f-d f-d syn-neg f-u
  f-v syn-add syn-add syn-add f-u f-v syn-add f-d f-s f-u syn-add
  syn-add f-d syn-neg f-s syn-neg f-v syn-add syn-add syn-add f-d f-s
  f-u syn-add f-d syn-neg f-s syn-neg f-v syn-add syn-add syn-add
  syn-add f-d f-d syn-neg f-u f-v syn-add syn-add syn-add f-d f-s f-u
  syn-add f-d syn-neg f-s syn-neg f-v syn-add syn-add ax-add-assoc f-d
  f-d f-s f-u syn-add f-d syn-neg f-s syn-neg f-v syn-add syn-add
  syn-add f-d syn-neg f-u f-v syn-add syn-add f-d ax-eq-refl f-s f-u
  syn-add f-d syn-neg f-s syn-neg f-v syn-add syn-add syn-add f-s f-d
  syn-neg f-s syn-neg f-u f-v syn-add syn-add syn-add syn-add f-d
  syn-neg f-u f-v syn-add syn-add f-s f-u syn-add f-d syn-neg f-s
  syn-neg f-v syn-add syn-add syn-add f-s f-u f-d syn-neg f-s syn-neg
  f-v syn-add syn-add syn-add syn-add f-s f-d syn-neg f-s syn-neg f-u
  f-v syn-add syn-add syn-add syn-add f-s f-u f-d syn-neg f-s syn-neg
  f-v syn-add syn-add ax-add-assoc f-s f-s f-u f-d syn-neg f-s syn-neg
  f-v syn-add syn-add syn-add f-d syn-neg f-s syn-neg f-u f-v syn-add
  syn-add syn-add f-s ax-eq-refl f-u f-d syn-neg f-s syn-neg f-v syn-add
  syn-add syn-add f-d syn-neg f-u f-s syn-neg f-v syn-add syn-add
  syn-add f-d syn-neg f-s syn-neg f-u f-v syn-add syn-add syn-add f-u
  f-d syn-neg f-s syn-neg f-v syn-add lem-add-left-comm f-d syn-neg f-d
  syn-neg f-u f-s syn-neg f-v syn-add syn-add f-s syn-neg f-u f-v
  syn-add syn-add f-d syn-neg ax-eq-refl f-u f-s syn-neg f-v syn-add
  syn-add f-s syn-neg f-u f-v syn-add syn-add f-s syn-neg f-u f-v
  syn-add syn-add f-u f-s syn-neg f-v lem-add-left-comm f-s syn-neg f-s
  syn-neg f-u f-v syn-add f-u f-v syn-add f-s syn-neg ax-eq-refl f-u f-v
  syn-add ax-eq-refl ax-add-cong lem-eq-trans ax-add-cong lem-eq-trans
  ax-add-cong lem-eq-trans f-s f-d syn-neg f-s syn-neg f-u f-v syn-add
  syn-add syn-add syn-add f-d syn-neg f-s f-s syn-neg f-u f-v syn-add
  syn-add syn-add syn-add f-d syn-neg f-u f-v syn-add syn-add f-s f-d
  syn-neg f-s syn-neg f-u f-v syn-add syn-add lem-add-left-comm f-d
  syn-neg f-d syn-neg f-s f-s syn-neg f-u f-v syn-add syn-add syn-add
  f-u f-v syn-add f-d syn-neg ax-eq-refl f-s f-u f-v syn-add
  lem-cancel-head-pn ax-add-cong lem-eq-trans lem-eq-trans ax-add-cong
  lem-eq-trans f-d f-u f-v syn-add lem-cancel-head-pn lem-eq-trans
  lem-eq-trans f-u f-v syn-add f-u f-v syn-add f-u f-v syn-add f-u f-v
  syn-add f-u f-v syn-add f-u f-u f-v f-v f-u ax-eq-refl f-v ax-eq-refl
  ax-add-cong f-u f-v syn-add ax-eq-refl lem-eq-trans lem-eq-sym
  lem-eq-trans $.


$( --- 15. P14: Incremental IBLT Prefix Cache Equals Full Rebuild ---       $)
$( P14 insert step: if the cache x0 equals the rebuild x1, then after `insert(s1)` it equals $)
$( the rebuild of the larger map.                                           $)
${
  thm-iblt-insert-step.1 $e |- ( x0 =s x1 ) $.
  thm-iblt-insert-step $p |- ( ( x0 +s s1 ) =s ( x1 +s s1 ) ) $=
    f-x0 f-x1 f-s1 f-s1 thm-iblt-insert-step.1 f-s1 ax-eqs-refl
    ax-sadd-cong $.
$}

$( P14 erase step: if the cache equals the rebuild of a map holding s1 (rest x1), `erase(s1)` $)
$( yields the rebuild of the rest.                                          $)
${
  thm-iblt-erase-step.1  $e |- ( x0 =s ( x1 +s s1 ) ) $.
  thm-iblt-erase-step $p |- ( ( x0 -s s1 ) =s x1 ) $=
    f-x0 f-s1 syn-ssub f-x1 f-s1 syn-sadd f-s1 syn-ssub f-x1 f-x0 f-x1
    f-s1 syn-sadd f-s1 f-s1 thm-iblt-erase-step.1 f-s1 ax-eqs-refl
    lem-ssub-cong f-x1 f-s1 lem-sadd-cancel-sub ax-eqs-trans $.
$}

$( P14 overwrite step: erase the old entry s1 then insert s2.               $)
${
  thm-iblt-overwrite-step.1 $e |- ( x0 =s ( x1 +s s1 ) ) $.
  thm-iblt-overwrite-step $p |- ( ( ( x0 -s s1 ) +s s2 ) =s ( x1 +s s2 ) ) $=
    f-x0 f-s1 syn-ssub f-x1 f-s2 f-s2 f-s1 f-x0 f-x1
    thm-iblt-overwrite-step.1 thm-iblt-erase-step f-s2 ax-eqs-refl
    ax-sadd-cong $.
$}

$( P14 trace: `insert a; insert b; insert c; erase b` from the empty array is bit-equal to $)
$( the rebuild of `{a, c}`.                                                 $)
thm-iblt-trace-equals-rebuild $p |- ( ( ( ( ( 0s +s s1 ) +s s2 ) +s s3 ) -s s2 ) =s ( ( 0s +s s1 ) +s s3 ) ) $=
  f-s2 syn-s0 f-s1 syn-sadd f-s2 syn-sadd f-s3 syn-sadd syn-s0 f-s1
  syn-sadd f-s3 syn-sadd syn-s0 f-s1 syn-sadd f-s2 f-s3
  lem-sadd-right-comm thm-iblt-erase-step $.

$( P14 merge: `A + B - base` of cached operands (A = base + x1, B = base + x2, disjoint) equals $)
$( the rebuild `base + (x1 + x2)`.                                          $)
${
  thm-iblt-cached-3way-merge.1 $e |- ( x0 =s ( s0 +s x1 ) ) $.
  thm-iblt-cached-3way-merge.2 $e |- ( x3 =s ( s0 +s x2 ) ) $.
  thm-iblt-cached-3way-merge $p |- ( ( ( x0 +s x3 ) -s s0 ) =s ( s0 +s ( x1 +s x2 ) ) ) $=
    f-x0 f-x3 syn-sadd f-s0 syn-ssub f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd
    syn-sadd f-s0 syn-ssub f-s0 f-x1 f-x2 syn-sadd syn-sadd f-x0 f-x3
    syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd syn-sadd f-s0 f-s0 f-x0
    f-s0 f-x1 syn-sadd f-x3 f-s0 f-x2 syn-sadd
    thm-iblt-cached-3way-merge.1 thm-iblt-cached-3way-merge.2 ax-sadd-cong
    f-s0 ax-eqs-refl lem-ssub-cong f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd
    syn-sadd f-s0 syn-ssub f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0
    syn-ssub syn-sadd f-s0 f-x1 f-x2 syn-sadd syn-sadd f-s0 f-x1 syn-sadd
    f-s0 f-x2 syn-sadd syn-sadd f-s0 syn-ssub f-s0 f-x1 syn-sadd f-s0 f-x2
    syn-sadd f-s0 syn-sneg syn-sadd syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2
    syn-sadd f-s0 syn-ssub syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd
    syn-sadd f-s0 syn-ssub f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd syn-sadd
    f-s0 syn-sneg syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0
    syn-sneg syn-sadd syn-sadd f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd
    syn-sadd f-s0 df-ssub f-s0 f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0
    syn-sneg ax-sadd-assoc ax-eqs-trans f-s0 f-x1 syn-sadd f-s0 f-x1
    syn-sadd f-s0 f-x2 syn-sadd f-s0 syn-sneg syn-sadd f-s0 f-x2 syn-sadd
    f-s0 syn-ssub f-s0 f-x1 syn-sadd ax-eqs-refl f-s0 f-x2 syn-sadd f-s0
    syn-ssub f-s0 f-x2 syn-sadd f-s0 syn-sneg syn-sadd f-s0 f-x2 syn-sadd
    f-s0 df-ssub ax-eqs-sym ax-sadd-cong ax-eqs-trans f-s1 f-s2 f-s0
    syn-ssub syn-sadd f-s2 f-s1 f-s0 syn-ssub syn-sadd syn-weqs f-s0 f-x1
    syn-sadd f-s0 f-x2 syn-sadd f-s0 syn-ssub syn-sadd f-s0 f-x1 f-x2
    syn-sadd syn-sadd syn-weqs syn-wa f-s0 f-x1 syn-sadd f-s0 f-x2
    syn-sadd f-s0 syn-ssub syn-sadd f-s0 f-x1 f-x2 syn-sadd syn-sadd
    syn-weqs f-s0 f-s1 f-s2 f-x1 f-x2 thm-lthash-3way-merge-comm f-s1 f-s2
    f-s0 syn-ssub syn-sadd f-s2 f-s1 f-s0 syn-ssub syn-sadd syn-weqs f-s0
    f-x1 syn-sadd f-s0 f-x2 syn-sadd f-s0 syn-ssub syn-sadd f-s0 f-x1 f-x2
    syn-sadd syn-sadd syn-weqs ax-and-er ax-mp ax-eqs-trans ax-eqs-trans $.
$}

$( --- 16. Waves 3-4: rebuild function on records, helper lemmas ---        $)
$c rec $.
syn-rec          $a nat rec ( nj , nw ) $.
ax-neq-rec-cong          $a |- ( ( nj =n nm ) -> ( ( nw =n ne ) -> ( rec ( nj , nw ) =n rec ( nm , ne ) ) ) ) $.

$( Contraposition as a formula: `(A -> ~B) -> (B -> ~A)`.                   $)
lem-con2t $p |- ( ( ph -> ~ ps ) -> ( ps -> ~ ph ) ) $=
  f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn f-ps syn-wn syn-wi f-ps
  f-ph syn-wn syn-wi f-ph f-ps syn-wn syn-wi f-ph f-ps syn-wn syn-wi
  f-ph syn-wn syn-wn syn-wa f-ps syn-wn f-ph syn-wn syn-wn f-ph f-ps
  syn-wn syn-wi f-ph syn-wn syn-wn ax-and-pr f-ph f-ps syn-wn syn-wi
  f-ph syn-wn syn-wn syn-wa f-ps syn-wn syn-wi f-ph f-ps syn-wn syn-wi
  f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn syn-wa f-ps syn-wn syn-wi
  syn-wi f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn syn-wa f-ph f-ps
  syn-wn f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn syn-wa f-ph syn-wn
  syn-wn f-ph f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn ax-and-er f-ph
  lem-notnotr lem-syl f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn
  ax-and-el lem-mpd f-ph f-ps syn-wn syn-wi f-ph syn-wn syn-wn syn-wa
  f-ps syn-wn syn-wi f-ph f-ps syn-wn syn-wi ax-1 ax-mp lem-syld f-ph
  syn-wn f-ps ax-3 lem-syl $.

$( --- 17. P15: TierTable Hot/Cold Split and Pre-Unlink Re-Promotion ---    $)
$( P15a: eviction of clean sealed keys leaves every lookup of (Hot union Cold_ridx) equal. $)
$( Guards: a key is evicted only if entry and class rebuild its hot record exactly; every $)
$( other key is untouched.                                                  $)
${
  thm-tier-evict-lookup.1 $e |- ( q0 -> ( na =n nh ) ) $.
  thm-tier-evict-lookup.2 $e |- ( q0 -> ( rec ( nj , nw ) =n nh ) ) $.
  thm-tier-evict-lookup.3 $e |- ( q0 -> ( nd =n rec ( nj , nw ) ) ) $.
  thm-tier-evict-lookup.4 $e |- ( ~ q0 -> ( nd =n na ) ) $.
  thm-tier-evict-lookup $p |- ( nd =n na ) $=
    f-q0 f-nd f-na syn-neqw f-q0 f-nh f-na syn-neqw f-nd f-na syn-neqw
    f-q0 f-na f-nh syn-neqw f-nh f-na syn-neqw thm-tier-evict-lookup.1
    f-na f-nh ax-neq-sym lem-syl f-q0 f-nd f-nh syn-neqw f-nh f-na
    syn-neqw f-nd f-na syn-neqw syn-wi f-q0 f-nj f-nw syn-rec f-nh
    syn-neqw f-nd f-nh syn-neqw thm-tier-evict-lookup.2 f-q0 f-nd f-nj
    f-nw syn-rec syn-neqw f-nj f-nw syn-rec f-nh syn-neqw f-nd f-nh
    syn-neqw syn-wi thm-tier-evict-lookup.3 f-nd f-nj f-nw syn-rec f-nh
    ax-neq-trans lem-syl lem-mpd f-nd f-nh f-na ax-neq-trans lem-syl
    lem-mpd thm-tier-evict-lookup.4 lem-cases $.
$}

$( P15a liveness: a key has lifecycle result `s` after eviction iff it had it before. $)
${
  thm-tier-evict-liveness.1 $e |- ( q0 -> ( na =n nh ) ) $.
  thm-tier-evict-liveness.2 $e |- ( q0 -> ( rec ( nj , nw ) =n nh ) ) $.
  thm-tier-evict-liveness.3 $e |- ( q0 -> ( nd =n rec ( nj , nw ) ) ) $.
  thm-tier-evict-liveness.4 $e |- ( ~ q0 -> ( nd =n na ) ) $.
  thm-tier-evict-liveness $p |- ( ( ( na =n ns ) -> ( nd =n ns ) ) /\ ( ( nd =n ns ) -> ( na =n ns ) ) ) $=
    f-nd f-ns syn-neqw f-na f-ns syn-neqw syn-wi f-na f-ns syn-neqw f-nd
    f-ns syn-neqw syn-wi f-nd f-ns syn-neqw f-na f-ns syn-neqw syn-wi
    syn-wa f-na f-nd syn-neqw f-nd f-ns syn-neqw f-na f-ns syn-neqw syn-wi
    f-nd f-na syn-neqw f-na f-nd syn-neqw f-q0 f-nj f-nw f-na f-nd f-nh
    thm-tier-evict-liveness.1 thm-tier-evict-liveness.2
    thm-tier-evict-liveness.3 thm-tier-evict-liveness.4
    thm-tier-evict-lookup f-nd f-na ax-neq-sym ax-mp f-na f-nd f-ns
    ax-neq-trans ax-mp f-na f-ns syn-neqw f-nd f-ns syn-neqw syn-wi f-nd
    f-ns syn-neqw f-na f-ns syn-neqw syn-wi f-na f-ns syn-neqw f-nd f-ns
    syn-neqw syn-wi f-nd f-ns syn-neqw f-na f-ns syn-neqw syn-wi syn-wa
    syn-wi f-nd f-na syn-neqw f-na f-ns syn-neqw f-nd f-ns syn-neqw syn-wi
    f-q0 f-nj f-nw f-na f-nd f-nh thm-tier-evict-liveness.1
    thm-tier-evict-liveness.2 thm-tier-evict-liveness.3
    thm-tier-evict-liveness.4 thm-tier-evict-lookup f-nd f-na f-ns
    ax-neq-trans ax-mp f-na f-ns syn-neqw f-nd f-ns syn-neqw syn-wi f-nd
    f-ns syn-neqw f-na f-ns syn-neqw syn-wi ax-and-pr ax-mp ax-mp $.
$}

$( P15a reopen: a 0x80-flagged `index.snap` is accepted (q0) only if the `.ridx` matches its $)
$( recorded checksum; with the class round trip the cold record is the one evicted. $)
${
  thm-tier-cold-reopen.1 $e |- ( q0 -> ( nm =n nj ) ) $.
  thm-tier-cold-reopen.2 $e |- q0 $.
  thm-tier-cold-reopen.3 $e |- ( ne =n nw ) $.
  thm-tier-cold-reopen.4 $e |- ( rec ( nj , nw ) =n nh ) $.
  thm-tier-cold-reopen $p |- ( rec ( nm , ne ) =n nh ) $=
    f-nj f-nw syn-rec f-nh syn-neqw f-nm f-ne syn-rec f-nh syn-neqw
    thm-tier-cold-reopen.4 f-nm f-ne syn-rec f-nj f-nw syn-rec syn-neqw
    f-nj f-nw syn-rec f-nh syn-neqw f-nm f-ne syn-rec f-nh syn-neqw syn-wi
    f-ne f-nw syn-neqw f-nm f-ne syn-rec f-nj f-nw syn-rec syn-neqw
    thm-tier-cold-reopen.3 f-nm f-nj syn-neqw f-ne f-nw syn-neqw f-nm f-ne
    syn-rec f-nj f-nw syn-rec syn-neqw syn-wi f-q0 f-nm f-nj syn-neqw
    thm-tier-cold-reopen.2 thm-tier-cold-reopen.1 ax-mp f-nm f-ne f-nj
    f-nw ax-neq-rec-cong ax-mp ax-mp f-nm f-ne syn-rec f-nj f-nw syn-rec
    f-nh ax-neq-trans ax-mp ax-mp $.
$}

$( `~ (A /\ B) -> (A -> ~ B)`.                                              $)
lem-nand $p |- ( ~ ( ph /\ ps ) -> ( ph -> ~ ps ) ) $=
  f-ph f-ps syn-wa syn-wn f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps
  syn-wn f-ph f-ph f-ps syn-wa syn-wn f-ph ax-and-pr f-ph f-ps syn-wa
  syn-wn f-ph syn-wa f-ps syn-wn syn-wi f-ph f-ps syn-wa syn-wn f-ph
  f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wi syn-wi f-ph f-ps
  syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wn f-ps syn-wn f-ph
  f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn f-ps syn-wn syn-wn
  syn-wn syn-wi f-ps syn-wn syn-wn syn-wn f-ph f-ps syn-wa syn-wn f-ph
  syn-wa f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wa
  f-ps syn-wn syn-wn syn-wn f-ps syn-wn syn-wn f-ph f-ps syn-wa syn-wn
  f-ph syn-wa f-ps syn-wn syn-wn ax-and-pr f-ph f-ps syn-wa syn-wn f-ph
  syn-wa f-ps syn-wn syn-wn syn-wa f-ps syn-wn syn-wn syn-wn syn-wi f-ph
  f-ps syn-wa syn-wn f-ph syn-wa f-ph f-ps syn-wa syn-wn f-ph syn-wa
  f-ps syn-wn syn-wn syn-wa f-ps syn-wn syn-wn syn-wn syn-wi syn-wi f-ph
  f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wa f-ph f-ps
  syn-wa f-ps syn-wn syn-wn syn-wn f-ph f-ps syn-wa syn-wn f-ph syn-wa
  f-ps syn-wn syn-wn syn-wa f-ps f-ph f-ps syn-wa f-ph f-ps syn-wa
  syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wa f-ps syn-wn syn-wn f-ps
  f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn ax-and-er f-ps
  lem-notnotr lem-syl f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn
  syn-wn syn-wa f-ph f-ps f-ph f-ps syn-wa syn-wi f-ph f-ps syn-wa
  syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wa f-ph f-ps syn-wa syn-wn
  f-ph syn-wa f-ph f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn
  syn-wn ax-and-el f-ph f-ps syn-wa syn-wn f-ph ax-and-er lem-syl f-ph
  f-ps ax-and-pr lem-syl lem-mpd f-ph f-ps syn-wa syn-wn f-ph syn-wa
  f-ps syn-wn syn-wn syn-wa f-ph f-ps syn-wa syn-wn f-ph f-ps syn-wa
  f-ps syn-wn syn-wn syn-wn syn-wi f-ph f-ps syn-wa syn-wn f-ph syn-wa
  f-ps syn-wn syn-wn syn-wa f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ph
  f-ps syn-wa syn-wn f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn
  syn-wn ax-and-el f-ph f-ps syn-wa syn-wn f-ph ax-and-el lem-syl f-ph
  f-ps syn-wa f-ps syn-wn syn-wn syn-wn lem-notg lem-syl lem-mpd f-ph
  f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wn syn-wa f-ps syn-wn
  syn-wn syn-wn syn-wi f-ph f-ps syn-wa syn-wn f-ph syn-wa ax-1 ax-mp
  lem-syld f-ps syn-wn syn-wn lem-pm201 lem-syl f-ps syn-wn lem-notnotr
  lem-syl f-ph f-ps syn-wa syn-wn f-ph syn-wa f-ps syn-wn syn-wi f-ph
  f-ps syn-wa syn-wn ax-1 ax-mp lem-syld $.

$( P15b: at every crash cut no unlinked segment has keys that `index.snap` omits, and recovery $)
$( never needs the index of an unlinked segment. Guards: thaw, then a durable superseding $)
$( snapshot, then the unlink frame, then unlink.                            $)
${
  thm-tier-preunlink-no-dangling.1 $e |- ( q0 -> q1 ) $.
  thm-tier-preunlink-no-dangling.2 $e |- ( q1 -> q6 ) $.
  thm-tier-preunlink-no-dangling.3 $e |- ( q1 -> ( q3 -> q4 ) ) $.
  thm-tier-preunlink-no-dangling.4 $e |- ( q6 -> ~ q5 ) $.
  thm-tier-preunlink-no-dangling.5 $e |- ( q2 -> ( ( q3 /\ ~ q4 ) \/ ( q4 /\ q5 ) ) ) $.
  thm-tier-preunlink-no-dangling.6 $e |- ( q7 -> ( q2 \/ ~ q1 ) ) $.
  thm-tier-preunlink-no-dangling $p |- ( ~ ( q0 /\ q2 ) /\ ~ ( q0 /\ q7 ) ) $=
    f-q0 f-q7 syn-wa syn-wn f-q0 f-q2 syn-wa syn-wn f-q0 f-q7 syn-wa
    syn-wn syn-wa f-q0 f-q7 syn-wa f-q0 f-q0 f-q7 syn-wa f-q0 f-q7 syn-wa
    f-q0 f-q0 f-q7 syn-wa lem-id f-q0 f-q7 ax-and-el lem-syl f-q0 f-q7
    syn-wa f-q2 f-q1 syn-wn syn-wo f-q0 syn-wn f-q0 f-q7 syn-wa f-q7 f-q2
    f-q1 syn-wn syn-wo f-q0 f-q7 syn-wa f-q0 f-q7 syn-wa f-q7 f-q0 f-q7
    syn-wa lem-id f-q0 f-q7 ax-and-er lem-syl
    thm-tier-preunlink-no-dangling.6 lem-syl f-q2 f-q1 syn-wn f-q0 syn-wn
    f-q0 f-q2 syn-wn syn-wi f-q2 f-q0 syn-wn syn-wi f-q0 f-q2 syn-wa
    syn-wn f-q0 f-q2 syn-wn syn-wi f-q0 f-q2 syn-wa f-q5 f-q0 f-q2 syn-wa
    f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo f-q5 f-q0 f-q2 syn-wa
    f-q2 f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo f-q0 f-q2 syn-wa
    f-q0 f-q2 syn-wa f-q2 f-q0 f-q2 syn-wa lem-id f-q0 f-q2 ax-and-er
    lem-syl thm-tier-preunlink-no-dangling.5 lem-syl f-q0 f-q2 syn-wa f-q4
    f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa
    syn-wo f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q0 f-q2 syn-wa f-q4
    f-q5 syn-wa f-q5 syn-wi syn-wi f-q4 f-q5 ax-and-er f-q4 f-q5 syn-wa
    f-q5 syn-wi f-q0 f-q2 syn-wa ax-1 ax-mp f-q0 f-q2 syn-wa f-q3 f-q4
    syn-wn syn-wa f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4
    syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo f-q5 syn-wi syn-wi f-q0 f-q2
    syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 f-q3 f-q4
    syn-wn syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-pr f-q0
    f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi f-q0 f-q2
    syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi
    syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q4 f-q5 f-q0
    f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 f-q0 f-q2 syn-wa
    f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 syn-wn syn-wa f-q3 f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-er f-q3 f-q4 syn-wn ax-and-el
    lem-syl f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q1 f-q3 f-q4
    syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2
    syn-wa f-q1 f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2 syn-wa f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa lem-id f-q0 f-q2 syn-wa f-q3
    f-q4 syn-wn syn-wa ax-and-el lem-syl f-q0 f-q2 syn-wa f-q0 f-q1 f-q0
    f-q2 syn-wa f-q0 f-q2 syn-wa f-q0 f-q0 f-q2 syn-wa lem-id f-q0 f-q2
    ax-and-el lem-syl thm-tier-preunlink-no-dangling.1 lem-syl lem-syl
    thm-tier-preunlink-no-dangling.3 lem-syl lem-mpd f-q0 f-q2 syn-wa f-q3
    f-q4 syn-wn syn-wa syn-wa f-q4 syn-wn f-q4 f-q5 syn-wi f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 syn-wn syn-wa f-q4
    syn-wn f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-er f-q3 f-q4
    syn-wn ax-and-er lem-syl f-q4 f-q5 lem-notg lem-syl lem-mpd f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi f-q0 f-q2 syn-wa
    ax-1 ax-mp lem-syld f-q3 f-q4 syn-wn syn-wa f-q5 syn-wi f-q4 f-q5
    syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo
    f-q5 syn-wi syn-wi syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa
    f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4
    f-q5 syn-wa syn-wo f-q5 syn-wi syn-wi syn-wi syn-wi f-q3 f-q4 syn-wn
    syn-wa f-q4 f-q5 syn-wa f-q5 ax-or-e f-q3 f-q4 syn-wn syn-wa f-q5
    syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4 f-q5
    syn-wa syn-wo f-q5 syn-wi syn-wi syn-wi f-q0 f-q2 syn-wa ax-1 ax-mp
    lem-mpd lem-mpd lem-mpd f-q0 f-q2 syn-wa f-q6 f-q5 syn-wn f-q0 f-q2
    syn-wa f-q1 f-q6 f-q0 f-q2 syn-wa f-q0 f-q1 f-q0 f-q2 syn-wa f-q0 f-q2
    syn-wa f-q0 f-q0 f-q2 syn-wa lem-id f-q0 f-q2 ax-and-el lem-syl
    thm-tier-preunlink-no-dangling.1 lem-syl
    thm-tier-preunlink-no-dangling.2 lem-syl
    thm-tier-preunlink-no-dangling.4 lem-syl lem-refute f-q0 f-q2 lem-nand
    ax-mp f-q0 f-q2 lem-con2t ax-mp f-q0 f-q1
    thm-tier-preunlink-no-dangling.1 lem-con3 lem-jao lem-syl lem-refute
    f-q0 f-q2 syn-wa syn-wn f-q0 f-q7 syn-wa syn-wn f-q0 f-q2 syn-wa
    syn-wn f-q0 f-q7 syn-wa syn-wn syn-wa syn-wi f-q0 f-q2 syn-wa f-q5
    f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo f-q5
    f-q0 f-q2 syn-wa f-q2 f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo
    f-q0 f-q2 syn-wa f-q0 f-q2 syn-wa f-q2 f-q0 f-q2 syn-wa lem-id f-q0
    f-q2 ax-and-er lem-syl thm-tier-preunlink-no-dangling.5 lem-syl f-q0
    f-q2 syn-wa f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4
    f-q5 syn-wa syn-wo f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q0 f-q2
    syn-wa f-q4 f-q5 syn-wa f-q5 syn-wi syn-wi f-q4 f-q5 ax-and-er f-q4
    f-q5 syn-wa f-q5 syn-wi f-q0 f-q2 syn-wa ax-1 ax-mp f-q0 f-q2 syn-wa
    f-q3 f-q4 syn-wn syn-wa f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3
    f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo f-q5 syn-wi syn-wi f-q0
    f-q2 syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 f-q3
    f-q4 syn-wn syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-pr
    f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi f-q0 f-q2
    syn-wa f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi
    syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q4 f-q5 f-q0
    f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 f-q0 f-q2 syn-wa
    f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 syn-wn syn-wa f-q3 f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-er f-q3 f-q4 syn-wn ax-and-el
    lem-syl f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q1 f-q3 f-q4
    syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2
    syn-wa f-q1 f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q0 f-q2 syn-wa f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa lem-id f-q0 f-q2 syn-wa f-q3
    f-q4 syn-wn syn-wa ax-and-el lem-syl f-q0 f-q2 syn-wa f-q0 f-q1 f-q0
    f-q2 syn-wa f-q0 f-q2 syn-wa f-q0 f-q0 f-q2 syn-wa lem-id f-q0 f-q2
    ax-and-el lem-syl thm-tier-preunlink-no-dangling.1 lem-syl lem-syl
    thm-tier-preunlink-no-dangling.3 lem-syl lem-mpd f-q0 f-q2 syn-wa f-q3
    f-q4 syn-wn syn-wa syn-wa f-q4 syn-wn f-q4 f-q5 syn-wi f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q3 f-q4 syn-wn syn-wa f-q4
    syn-wn f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa ax-and-er f-q3 f-q4
    syn-wn ax-and-er lem-syl f-q4 f-q5 lem-notg lem-syl lem-mpd f-q0 f-q2
    syn-wa f-q3 f-q4 syn-wn syn-wa syn-wa f-q5 syn-wi f-q0 f-q2 syn-wa
    ax-1 ax-mp lem-syld f-q3 f-q4 syn-wn syn-wa f-q5 syn-wi f-q4 f-q5
    syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4 f-q5 syn-wa syn-wo
    f-q5 syn-wi syn-wi syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 syn-wn syn-wa
    f-q5 syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4
    f-q5 syn-wa syn-wo f-q5 syn-wi syn-wi syn-wi syn-wi f-q3 f-q4 syn-wn
    syn-wa f-q4 f-q5 syn-wa f-q5 ax-or-e f-q3 f-q4 syn-wn syn-wa f-q5
    syn-wi f-q4 f-q5 syn-wa f-q5 syn-wi f-q3 f-q4 syn-wn syn-wa f-q4 f-q5
    syn-wa syn-wo f-q5 syn-wi syn-wi syn-wi f-q0 f-q2 syn-wa ax-1 ax-mp
    lem-mpd lem-mpd lem-mpd f-q0 f-q2 syn-wa f-q6 f-q5 syn-wn f-q0 f-q2
    syn-wa f-q1 f-q6 f-q0 f-q2 syn-wa f-q0 f-q1 f-q0 f-q2 syn-wa f-q0 f-q2
    syn-wa f-q0 f-q0 f-q2 syn-wa lem-id f-q0 f-q2 ax-and-el lem-syl
    thm-tier-preunlink-no-dangling.1 lem-syl
    thm-tier-preunlink-no-dangling.2 lem-syl
    thm-tier-preunlink-no-dangling.4 lem-syl lem-refute f-q0 f-q2 syn-wa
    syn-wn f-q0 f-q7 syn-wa syn-wn ax-and-pr ax-mp ax-mp $.
$}

$( --- 18. P16: Snapshot Watermark Isolation, Scrub and Hot Backup ---      $)
$( P16a: no writer append, WAL unlink or compaction changes a byte below the watermark of a $)
$( pinned descriptor. Guards: appends land at or past the watermark; unlink and compaction $)
$( never write the old inode.                                               $)
${
  thm-snap-pinned-byte-stable.1 $e |- ( q0 -> ( q2 -> ~ ( ns lt nw ) ) ) $.
  thm-snap-pinned-byte-stable.2 $e |- ( q1 -> ~ q2 ) $.
  thm-snap-pinned-byte-stable.3 $e |- ( ~ q2 -> ( nd =n nh ) ) $.
  thm-snap-pinned-byte-stable $p |- ( ( q0 \/ q1 ) -> ( ( ns lt nw ) -> ( nd =n nh ) ) ) $=
    f-q0 f-q1 syn-wo f-q2 syn-wn f-nd f-nh syn-neqw f-ns f-nw syn-wlt f-q0
    f-q1 f-ns f-nw syn-wlt f-q2 syn-wn syn-wi f-q0 f-q2 f-ns f-nw syn-wlt
    syn-wn syn-wi f-ns f-nw syn-wlt f-q2 syn-wn syn-wi
    thm-snap-pinned-byte-stable.1 f-q2 f-ns f-nw syn-wlt lem-con2t lem-syl
    f-q1 f-q2 syn-wn f-ns f-nw syn-wlt f-q2 syn-wn syn-wi
    thm-snap-pinned-byte-stable.2 f-q2 syn-wn f-ns f-nw syn-wlt ax-1
    lem-syl lem-jao f-q2 syn-wn f-nd f-nh syn-neqw syn-wi f-q0 f-q1 syn-wo
    f-q2 syn-wn f-nd f-nh syn-neqw syn-wi syn-wi
    thm-snap-pinned-byte-stable.3 f-q2 syn-wn f-nd f-nh syn-neqw syn-wi
    f-q0 f-q1 syn-wo ax-1 ax-mp lem-syld $.
$}

$( P16a induction step: watermark <= length stays true under events that keep or extend the $)
$( length of an append-only file, so later appends again land past the watermark. $)
${
  thm-snap-watermark-step.1 $e |- ( nw lt suc nn ) $.
  thm-snap-watermark-step.2 $e |- ( q0 -> ( ( nm =n nn ) \/ ( nn lt nm ) ) ) $.
  thm-snap-watermark-step $p |- ( q0 -> ( nw lt suc nm ) ) $=
    f-q0 f-nm f-nn syn-neqw f-nn f-nm syn-wlt syn-wo f-nw f-nm syn-suc
    syn-wlt thm-snap-watermark-step.2 f-nm f-nn syn-neqw f-nn f-nm syn-wlt
    f-nw f-nm syn-suc syn-wlt f-nm f-nn syn-neqw f-nn syn-suc f-nm syn-suc
    syn-neqw f-nw f-nm syn-suc syn-wlt f-nm f-nn syn-neqw f-nn f-nm
    syn-neqw f-nn syn-suc f-nm syn-suc syn-neqw f-nm f-nn ax-neq-sym f-nn
    f-nm ax-suc-cong lem-syl f-nw f-nn syn-suc syn-wlt f-nn syn-suc f-nm
    syn-suc syn-neqw f-nw f-nm syn-suc syn-wlt syn-wi
    thm-snap-watermark-step.1 f-nn syn-suc f-nm syn-suc syn-neqw f-nw f-nn
    syn-suc syn-wlt f-nw f-nm syn-suc syn-wlt f-nw f-nn syn-suc f-nm
    syn-suc ax-lt-cong-r lem-com12 ax-mp lem-syl f-nn f-nm syn-wlt f-nn
    syn-suc f-nm syn-suc syn-wlt f-nw f-nm syn-suc syn-wlt f-nn f-nm
    ax-lt-suc-mono f-nw f-nn syn-suc syn-wlt f-nn syn-suc f-nm syn-suc
    syn-wlt f-nw f-nm syn-suc syn-wlt syn-wi thm-snap-watermark-step.1
    f-nw f-nn syn-suc f-nm syn-suc ax-lt-trans ax-mp lem-syl lem-jao
    lem-syl $.
$}

$( P16b: any check computed from a byte below the watermark and its position, here $)
$( rec(byte, position), has the same verdict after concurrent writer events. $)
${
  thm-snap-scrub-verdict-stable.1 $e |- ( q0 -> ( q2 -> ~ ( ns lt nw ) ) ) $.
  thm-snap-scrub-verdict-stable.2 $e |- ( q1 -> ~ q2 ) $.
  thm-snap-scrub-verdict-stable.3 $e |- ( ~ q2 -> ( nd =n nh ) ) $.
  thm-snap-scrub-verdict-stable $p |- ( ( q0 \/ q1 ) -> ( ( ns lt nw ) -> ( rec ( nd , ns ) =n rec ( nh , ns ) ) ) ) $=
    f-q0 f-q1 syn-wo f-nd f-nh syn-neqw f-nd f-ns syn-rec f-nh f-ns
    syn-rec syn-neqw f-ns f-nw syn-wlt f-q0 f-q1 f-q2 f-nw f-ns f-nd f-nh
    thm-snap-scrub-verdict-stable.1 thm-snap-scrub-verdict-stable.2
    thm-snap-scrub-verdict-stable.3 thm-snap-pinned-byte-stable f-nd f-nh
    syn-neqw f-nd f-ns syn-rec f-nh f-ns syn-rec syn-neqw syn-wi f-q0 f-q1
    syn-wo f-nd f-nh syn-neqw f-nd f-ns syn-rec f-nh f-ns syn-rec syn-neqw
    syn-wi syn-wi f-ns f-ns syn-neqw f-nd f-nh syn-neqw f-nd f-ns syn-rec
    f-nh f-ns syn-rec syn-neqw syn-wi f-ns ax-neq-refl f-nd f-nh syn-neqw
    f-ns f-ns syn-neqw f-nd f-ns syn-rec f-nh f-ns syn-rec syn-neqw f-nd
    f-ns f-nh f-ns ax-neq-rec-cong lem-com12 ax-mp f-nd f-nh syn-neqw f-nd
    f-ns syn-rec f-nh f-ns syn-rec syn-neqw syn-wi f-q0 f-q1 syn-wo ax-1
    ax-mp lem-syld $.
$}

$( P16b backup: a cloned byte keeps its value under later source appends and compactions. $)
$( Guards: a hard-linked sealed file is never written again; a copy is its own inode. $)
${
  thm-snap-backup-clone-stable.1 $e |- ( q0 \/ q1 ) $.
  thm-snap-backup-clone-stable.2 $e |- ( q0 -> ~ q2 ) $.
  thm-snap-backup-clone-stable.3 $e |- ( q1 -> ~ q3 ) $.
  thm-snap-backup-clone-stable.4 $e |- ( q0 -> ( ~ q2 -> ( nd =n nh ) ) ) $.
  thm-snap-backup-clone-stable.5 $e |- ( q1 -> ( ~ q3 -> ( nd =n nh ) ) ) $.
  thm-snap-backup-clone-stable $p |- ( nd =n nh ) $=
    f-q0 f-q1 syn-wo f-nd f-nh syn-neqw thm-snap-backup-clone-stable.1
    f-q0 f-q1 f-nd f-nh syn-neqw f-q0 f-q2 syn-wn f-nd f-nh syn-neqw
    thm-snap-backup-clone-stable.2 thm-snap-backup-clone-stable.4 lem-mpd
    f-q1 f-q3 syn-wn f-nd f-nh syn-neqw thm-snap-backup-clone-stable.3
    thm-snap-backup-clone-stable.5 lem-mpd lem-jao ax-mp $.
$}

$( P16c: an altered byte below the watermark that a check covers gives a finding, and the $)
$( scrub writes nothing. Coverage and collision freedom are assumed, not proved: some cells $)
$( are not covered (docs/FORMAL_WAVE3_4_PROOFS.md).                         $)
${
  thm-snap-scrub-detects.1 $e |- ( ( q0 /\ ( ( ns lt nw ) /\ q1 ) ) -> q2 ) $.
  thm-snap-scrub-detects.2 $e |- ( q2 -> q3 ) $.
  thm-snap-scrub-detects.3 $e |- ~ q4 $.
  thm-snap-scrub-detects $p |- ( ( ( q0 /\ ( ( ns lt nw ) /\ q1 ) ) -> q3 ) /\ ~ q4 ) $=
    f-q4 syn-wn f-q0 f-ns f-nw syn-wlt f-q1 syn-wa syn-wa f-q3 syn-wi f-q4
    syn-wn syn-wa thm-snap-scrub-detects.3 f-q0 f-ns f-nw syn-wlt f-q1
    syn-wa syn-wa f-q3 syn-wi f-q4 syn-wn f-q0 f-ns f-nw syn-wlt f-q1
    syn-wa syn-wa f-q3 syn-wi f-q4 syn-wn syn-wa syn-wi f-q0 f-ns f-nw
    syn-wlt f-q1 syn-wa syn-wa f-q2 f-q3 thm-snap-scrub-detects.1
    thm-snap-scrub-detects.2 lem-syl f-q0 f-ns f-nw syn-wlt f-q1 syn-wa
    syn-wa f-q3 syn-wi f-q4 syn-wn ax-and-pr ax-mp ax-mp $.
$}

$( --- 19. P17: Want/Have Closure Transfer and Multi-Ref Compare-and-Swap --- $)
$( P17a: D ends up holding every object of Closure_S(Wants). Guards: D is closed on Haves; an $)
$( object outside Closure_S(Haves) is sent unless D already holds it.       $)
${
  thm-repl-transfer-closes-wants.1 $e |- ( q1 -> q3 ) $.
  thm-repl-transfer-closes-wants.2 $e |- ( ( q0 /\ ~ q1 ) -> ( q2 \/ q3 ) ) $.
  thm-repl-transfer-closes-wants.3 $e |- ( ( q3 \/ q2 ) -> q4 ) $.
  thm-repl-transfer-closes-wants $p |- ( q0 -> q4 ) $=
    f-q1 f-q0 f-q4 syn-wi f-q1 f-q4 f-q0 f-q4 syn-wi f-q1 f-q3 f-q2 syn-wo
    f-q4 f-q1 f-q3 f-q3 f-q2 syn-wo thm-repl-transfer-closes-wants.1 f-q3
    f-q2 ax-or-il lem-syl thm-repl-transfer-closes-wants.3 lem-syl f-q4
    f-q0 ax-1 lem-syl f-q1 syn-wn f-q1 syn-wn f-q0 syn-wa f-q4 f-q0 f-q1
    syn-wn f-q0 ax-and-pr f-q1 syn-wn f-q0 syn-wa f-q4 syn-wi f-q1 syn-wn
    f-q1 syn-wn f-q0 syn-wa f-q4 syn-wi syn-wi f-q1 syn-wn f-q0 syn-wa
    f-q3 f-q2 syn-wo f-q4 f-q1 syn-wn f-q0 syn-wa f-q2 f-q3 syn-wo f-q3
    f-q2 syn-wo f-q1 syn-wn f-q0 syn-wa f-q0 f-q1 syn-wn syn-wa f-q2 f-q3
    syn-wo f-q1 syn-wn f-q0 syn-wa f-q0 f-q1 syn-wn f-q1 syn-wn f-q0
    syn-wa f-q1 syn-wn f-q0 syn-wa f-q0 f-q1 syn-wn f-q0 syn-wa lem-id
    f-q1 syn-wn f-q0 ax-and-er lem-syl f-q1 syn-wn f-q0 syn-wa f-q1 syn-wn
    f-q0 syn-wa f-q1 syn-wn f-q1 syn-wn f-q0 syn-wa lem-id f-q1 syn-wn
    f-q0 ax-and-el lem-syl lem-jca thm-repl-transfer-closes-wants.2
    lem-syl f-q2 f-q3 f-q3 f-q2 syn-wo f-q3 f-q2 ax-or-ir f-q3 f-q2
    ax-or-il lem-jao lem-syl thm-repl-transfer-closes-wants.3 lem-syl f-q1
    syn-wn f-q0 syn-wa f-q4 syn-wi f-q1 syn-wn ax-1 ax-mp lem-syld
    lem-cases $.
$}

$( P17b: no object of Closure_S(Haves) is sent: D holds it and only missing ids are fetched. $)
${
  thm-repl-no-resend.1   $e |- ( q1 -> q3 ) $.
  thm-repl-no-resend.2   $e |- ( q2 -> ~ q3 ) $.
  thm-repl-no-resend $p |- ( q1 -> ~ q2 ) $=
    f-q1 f-q3 f-q2 syn-wn thm-repl-no-resend.1 f-q2 f-q3 syn-wn syn-wi
    f-q3 f-q2 syn-wn syn-wi thm-repl-no-resend.2 f-q2 f-q3 lem-con2t ax-mp
    lem-syl $.
$}

$( P17a interrupted cycle: after any prefix of the send order, D plus what arrived is closed $)
$( under every edge. Guards: D was closed; a sent object's children are held or sent earlier. $)
${
  thm-repl-prefix-closed.1 $e |- ( ( q0 /\ q4 ) -> q1 ) $.
  thm-repl-prefix-closed.2 $e |- ( ( q2 /\ q4 ) -> ( q1 \/ ( q3 /\ ( nw lt nj ) ) ) ) $.
  thm-repl-prefix-closed $p |- ( ( ( q0 \/ ( q2 /\ ( nj lt ns ) ) ) /\ q4 ) -> ( q1 \/ ( q3 /\ ( nw lt ns ) ) ) ) $=
    f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 syn-wa f-q4 f-q1 f-q3
    f-nw f-ns syn-wlt syn-wa syn-wo f-q0 f-q2 f-nj f-ns syn-wlt syn-wa
    syn-wo f-q4 syn-wa f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4
    syn-wa f-q4 f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 syn-wa
    lem-id f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 ax-and-er
    lem-syl f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 syn-wa f-q0
    f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4
    syn-wa f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo f-q4 syn-wa f-q0 f-q2
    f-nj f-ns syn-wlt syn-wa syn-wo f-q0 f-q2 f-nj f-ns syn-wlt syn-wa
    syn-wo f-q4 syn-wa lem-id f-q0 f-q2 f-nj f-ns syn-wlt syn-wa syn-wo
    f-q4 ax-and-el lem-syl f-q0 f-q2 f-nj f-ns syn-wlt syn-wa f-q4 f-q1
    f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi f-q0 f-q0 f-q4 syn-wa f-q1
    f-q3 f-nw f-ns syn-wlt syn-wa syn-wo f-q4 f-q0 f-q4 ax-and-pr f-q0
    f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi f-q0 f-q0
    f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi syn-wi
    f-q0 f-q4 syn-wa f-q1 f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    thm-repl-prefix-closed.1 f-q1 f-q3 f-nw f-ns syn-wlt syn-wa ax-or-il
    lem-syl f-q0 f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    syn-wi f-q0 ax-1 ax-mp lem-syld f-q2 f-nj f-ns syn-wlt syn-wa f-q2
    f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo f-q4 f-q2 f-nj f-ns syn-wlt syn-wa f-q4 ax-and-pr f-q2
    f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q2 f-nj f-ns syn-wlt syn-wa f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    syn-wi syn-wi f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q1 f-q3 f-nw
    f-nj syn-wlt syn-wa syn-wo f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q2 f-q4 syn-wa f-q1 f-q3
    f-nw f-nj syn-wlt syn-wa syn-wo f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa f-q2 f-q4 f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q2 f-nj
    f-ns syn-wlt syn-wa f-q2 f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa
    f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q2 f-nj f-ns syn-wlt
    syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa lem-id f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 ax-and-el lem-syl f-q2 f-nj f-ns syn-wlt ax-and-el
    lem-syl f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q4 f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa lem-id f-q2 f-nj f-ns syn-wlt syn-wa f-q4 ax-and-er lem-syl
    lem-jca thm-repl-prefix-closed.2 lem-syl f-q2 f-nj f-ns syn-wlt syn-wa
    f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q1 f-q3 f-nw f-nj syn-wlt syn-wa syn-wo f-q1
    f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi f-q2 f-nj f-ns syn-wlt
    syn-wa f-q4 syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw
    f-nj syn-wlt syn-wa syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    f-q3 f-nw f-nj syn-wlt syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa f-q3 f-nw f-nj syn-wlt syn-wa ax-and-pr f-q2 f-nj f-ns syn-wlt
    syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa syn-wa f-q1 f-q3 f-nw
    f-ns syn-wlt syn-wa syn-wo syn-wi f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj
    syn-wlt syn-wa syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi
    syn-wi f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj
    syn-wlt syn-wa syn-wa f-q3 f-nw f-ns syn-wlt syn-wa f-q1 f-q3 f-nw
    f-ns syn-wlt syn-wa syn-wo f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa
    f-q3 f-nw f-nj syn-wlt syn-wa syn-wa f-q3 f-nw f-ns syn-wlt f-q2 f-nj
    f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa syn-wa
    f-q3 f-nw f-nj syn-wlt syn-wa f-q3 f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa f-q3 f-nw f-nj syn-wlt syn-wa ax-and-er f-q3 f-nw f-nj syn-wlt
    ax-and-el lem-syl f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw
    f-nj syn-wlt syn-wa syn-wa f-nj f-ns syn-wlt f-nw f-ns syn-wlt f-q2
    f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa
    syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-nj f-ns syn-wlt
    f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt
    syn-wa syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj
    syn-wlt syn-wa syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q2
    f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa
    syn-wa lem-id f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj
    syn-wlt syn-wa ax-and-el lem-syl f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-nj f-ns syn-wlt f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa
    f-q2 f-nj f-ns syn-wlt syn-wa f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa lem-id f-q2 f-nj f-ns syn-wlt syn-wa f-q4 ax-and-el lem-syl
    f-q2 f-nj f-ns syn-wlt ax-and-er lem-syl lem-syl f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa syn-wa f-nw
    f-nj syn-wlt f-nj f-ns syn-wlt f-nw f-ns syn-wlt syn-wi f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa syn-wa f-q3
    f-nw f-nj syn-wlt syn-wa f-nw f-nj syn-wlt f-q2 f-nj f-ns syn-wlt
    syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt syn-wa ax-and-er f-q3 f-nw
    f-nj syn-wlt ax-and-er lem-syl f-nw f-nj f-ns ax-lt-trans lem-syl
    lem-mpd lem-jca f-q1 f-q3 f-nw f-ns syn-wlt syn-wa ax-or-ir lem-syl
    f-q2 f-nj f-ns syn-wlt syn-wa f-q4 syn-wa f-q3 f-nw f-nj syn-wlt
    syn-wa syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi f-q2
    f-nj f-ns syn-wlt syn-wa f-q4 syn-wa ax-1 ax-mp lem-syld f-q2 f-nj
    f-ns syn-wlt syn-wa f-q4 syn-wa f-q1 f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns
    syn-wlt syn-wa syn-wo syn-wi f-q1 f-q3 f-nw f-nj syn-wlt syn-wa syn-wo
    f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi syn-wi f-q1 f-q1 f-q3
    f-nw f-ns syn-wlt syn-wa syn-wo syn-wi f-q2 f-nj f-ns syn-wlt syn-wa
    f-q4 syn-wa f-q1 f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi
    syn-wi f-q1 f-q3 f-nw f-ns syn-wlt syn-wa ax-or-il f-q1 f-q1 f-q3 f-nw
    f-ns syn-wlt syn-wa syn-wo syn-wi f-q2 f-nj f-ns syn-wlt syn-wa f-q4
    syn-wa ax-1 ax-mp f-q1 f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    syn-wi f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q1 f-q3 f-nw f-nj syn-wlt syn-wa syn-wo f-q1
    f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi syn-wi syn-wi f-q2 f-nj
    f-ns syn-wlt syn-wa f-q4 syn-wa f-q1 f-q1 f-q3 f-nw f-ns syn-wlt
    syn-wa syn-wo syn-wi f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns
    syn-wlt syn-wa syn-wo syn-wi f-q1 f-q3 f-nw f-nj syn-wlt syn-wa syn-wo
    f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi syn-wi syn-wi syn-wi
    f-q1 f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa
    syn-wo ax-or-e f-q1 f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo syn-wi
    f-q3 f-nw f-nj syn-wlt syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa
    syn-wo syn-wi f-q1 f-q3 f-nw f-nj syn-wlt syn-wa syn-wo f-q1 f-q3 f-nw
    f-ns syn-wlt syn-wa syn-wo syn-wi syn-wi syn-wi f-q2 f-nj f-ns syn-wlt
    syn-wa f-q4 syn-wa ax-1 ax-mp lem-mpd lem-mpd lem-mpd f-q2 f-nj f-ns
    syn-wlt syn-wa f-q4 syn-wa f-q1 f-q3 f-nw f-ns syn-wlt syn-wa syn-wo
    syn-wi f-q2 f-nj f-ns syn-wlt syn-wa ax-1 ax-mp lem-syld lem-jao
    lem-syl lem-mpd $.
$}

$( P17c: with no crash and no other writer, a ref update installs every new value or none, $)
$( and one ref that does not fit leaves all unchanged. Guard: all checks precede any write. $)
${
  thm-repl-cas-all-or-nothing.1 $e |- ( q1 -> q0 ) $.
  thm-repl-cas-all-or-nothing.2 $e |- ( q1 -> ( ( nd =n nw ) /\ ( na =n nm ) ) ) $.
  thm-repl-cas-all-or-nothing.3 $e |- ( ~ q1 -> ( ( nd =n nh ) /\ ( na =n ne ) ) ) $.
  thm-repl-cas-all-or-nothing.4 $e |- ( q2 -> ~ q0 ) $.
  thm-repl-cas-all-or-nothing $p |- ( ( ( ( nd =n nw ) /\ ( na =n nm ) ) \/ ( ( nd =n nh ) /\ ( na =n ne ) ) ) /\ ( q2 -> ( ( nd =n nh ) /\ ( na =n ne ) ) ) ) $=
    f-q2 f-nd f-nh syn-neqw f-na f-ne syn-neqw syn-wa syn-wi f-nd f-nw
    syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh syn-neqw f-na f-ne
    syn-neqw syn-wa syn-wo f-q2 f-nd f-nh syn-neqw f-na f-ne syn-neqw
    syn-wa syn-wi syn-wa f-q2 f-q1 syn-wn f-nd f-nh syn-neqw f-na f-ne
    syn-neqw syn-wa f-q2 f-q0 syn-wn f-q1 syn-wn
    thm-repl-cas-all-or-nothing.4 f-q1 f-q0 thm-repl-cas-all-or-nothing.1
    lem-con3 lem-syl thm-repl-cas-all-or-nothing.3 lem-syl f-nd f-nw
    syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh syn-neqw f-na f-ne
    syn-neqw syn-wa syn-wo f-q2 f-nd f-nh syn-neqw f-na f-ne syn-neqw
    syn-wa syn-wi f-nd f-nw syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh
    syn-neqw f-na f-ne syn-neqw syn-wa syn-wo f-q2 f-nd f-nh syn-neqw f-na
    f-ne syn-neqw syn-wa syn-wi syn-wa syn-wi f-q1 f-nd f-nw syn-neqw f-na
    f-nm syn-neqw syn-wa f-nd f-nh syn-neqw f-na f-ne syn-neqw syn-wa
    syn-wo f-q1 f-nd f-nw syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nw
    syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh syn-neqw f-na f-ne
    syn-neqw syn-wa syn-wo thm-repl-cas-all-or-nothing.2 f-nd f-nw
    syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh syn-neqw f-na f-ne
    syn-neqw syn-wa ax-or-il lem-syl f-q1 syn-wn f-nd f-nh syn-neqw f-na
    f-ne syn-neqw syn-wa f-nd f-nw syn-neqw f-na f-nm syn-neqw syn-wa f-nd
    f-nh syn-neqw f-na f-ne syn-neqw syn-wa syn-wo
    thm-repl-cas-all-or-nothing.3 f-nd f-nw syn-neqw f-na f-nm syn-neqw
    syn-wa f-nd f-nh syn-neqw f-na f-ne syn-neqw syn-wa ax-or-ir lem-syl
    lem-cases f-nd f-nw syn-neqw f-na f-nm syn-neqw syn-wa f-nd f-nh
    syn-neqw f-na f-ne syn-neqw syn-wa syn-wo f-q2 f-nd f-nh syn-neqw f-na
    f-ne syn-neqw syn-wa syn-wi ax-and-pr ax-mp ax-mp $.
$}

$( P17c crash cut: the engine writes refs one at a time, so a crash can leave a mix of old and $)
$( new values; each ref still names a closed object.                        $)
${
  thm-repl-cas-crash-cut-closed.1 $e |- ( q0 \/ q1 ) $.
  thm-repl-cas-crash-cut-closed.2 $e |- q2 $.
  thm-repl-cas-crash-cut-closed.3 $e |- q3 $.
  thm-repl-cas-crash-cut-closed.4 $e |- ( q0 -> ( q2 -> q4 ) ) $.
  thm-repl-cas-crash-cut-closed.5 $e |- ( q1 -> ( q3 -> q4 ) ) $.
  thm-repl-cas-crash-cut-closed $p |- q4 $=
    f-q0 f-q1 syn-wo f-q4 thm-repl-cas-crash-cut-closed.1 f-q0 f-q1 f-q4
    f-q0 f-q2 f-q4 f-q2 f-q0 f-q2 syn-wi thm-repl-cas-crash-cut-closed.2
    f-q2 f-q0 ax-1 ax-mp thm-repl-cas-crash-cut-closed.4 lem-mpd f-q1 f-q3
    f-q4 f-q3 f-q1 f-q3 syn-wi thm-repl-cas-crash-cut-closed.3 f-q3 f-q1
    ax-1 ax-mp thm-repl-cas-crash-cut-closed.5 lem-mpd lem-jao ax-mp $.
$}

$( --- 20. P18: OID-Deduplicated, Barren-Subtree-Cached NFA Search ---      $)
$c plus $.
syn-nplus        $a nat ( nj plus nw ) $.
ax-nplus-mono            $a |- ( ~ ( nn lt nj ) -> ( ~ ( nm lt nw ) -> ~ ( ( nn plus nm ) lt ( nj plus nw ) ) ) ) $.

$( P18a: scanning each distinct blob id once gives every path the lines that scanning it $)
$( again would. Guards: the matcher is a function of the bytes and the options; equal ids $)
$( name equal bytes (no collision); the cache holds the result of its key.  $)
${
  thm-grep-blob-memo.1   $e |- ( na =n rec ( nj , nw ) ) $.
  thm-grep-blob-memo.2   $e |- ( q0 -> ( nm =n nj ) ) $.
  thm-grep-blob-memo.3   $e |- ( q0 -> ( nd =n rec ( nm , nw ) ) ) $.
  thm-grep-blob-memo.4   $e |- ( ~ q0 -> ( nd =n rec ( nj , nw ) ) ) $.
  thm-grep-blob-memo $p |- ( nd =n na ) $=
    f-q0 f-nd f-na syn-neqw f-q0 f-nj f-nw syn-rec f-na syn-neqw f-nd f-na
    syn-neqw f-nj f-nw syn-rec f-na syn-neqw f-q0 f-nj f-nw syn-rec f-na
    syn-neqw syn-wi f-na f-nj f-nw syn-rec syn-neqw f-nj f-nw syn-rec f-na
    syn-neqw thm-grep-blob-memo.1 f-na f-nj f-nw syn-rec ax-neq-sym ax-mp
    f-nj f-nw syn-rec f-na syn-neqw f-q0 ax-1 ax-mp f-q0 f-nd f-nj f-nw
    syn-rec syn-neqw f-nj f-nw syn-rec f-na syn-neqw f-nd f-na syn-neqw
    syn-wi f-q0 f-nm f-nw syn-rec f-nj f-nw syn-rec syn-neqw f-nd f-nj
    f-nw syn-rec syn-neqw f-q0 f-nw f-nw syn-neqw f-nm f-nw syn-rec f-nj
    f-nw syn-rec syn-neqw f-nw f-nw syn-neqw f-q0 f-nw f-nw syn-neqw
    syn-wi f-nw ax-neq-refl f-nw f-nw syn-neqw f-q0 ax-1 ax-mp f-q0 f-nm
    f-nj syn-neqw f-nw f-nw syn-neqw f-nm f-nw syn-rec f-nj f-nw syn-rec
    syn-neqw syn-wi thm-grep-blob-memo.2 f-nm f-nw f-nj f-nw
    ax-neq-rec-cong lem-syl lem-mpd f-q0 f-nd f-nm f-nw syn-rec syn-neqw
    f-nm f-nw syn-rec f-nj f-nw syn-rec syn-neqw f-nd f-nj f-nw syn-rec
    syn-neqw syn-wi thm-grep-blob-memo.3 f-nd f-nm f-nw syn-rec f-nj f-nw
    syn-rec ax-neq-trans lem-syl lem-mpd f-nd f-nj f-nw syn-rec f-na
    ax-neq-trans lem-syl lem-mpd f-q0 syn-wn f-nj f-nw syn-rec f-na
    syn-neqw f-nd f-na syn-neqw f-nj f-nw syn-rec f-na syn-neqw f-q0
    syn-wn f-nj f-nw syn-rec f-na syn-neqw syn-wi f-na f-nj f-nw syn-rec
    syn-neqw f-nj f-nw syn-rec f-na syn-neqw thm-grep-blob-memo.1 f-na
    f-nj f-nw syn-rec ax-neq-sym ax-mp f-nj f-nw syn-rec f-na syn-neqw
    f-q0 syn-wn ax-1 ax-mp f-q0 syn-wn f-nd f-nj f-nw syn-rec syn-neqw
    f-nj f-nw syn-rec f-na syn-neqw f-nd f-na syn-neqw syn-wi
    thm-grep-blob-memo.4 f-nd f-nj f-nw syn-rec f-na ax-neq-trans lem-syl
    lem-mpd lem-cases $.
$}

$( P18b: a pruned subtree has no match. Guards: the tree id and the prefix class are those $)
$( under which it was searched as a whole and found without a match (`0n`). $)
${
  thm-grep-barren-prune.1 $e |- ( q0 -> ( nm =n nj ) ) $.
  thm-grep-barren-prune.2 $e |- ( q0 -> ( nw =n ne ) ) $.
  thm-grep-barren-prune.3 $e |- ( q0 -> ( rec ( nm , nw ) =n 0n ) ) $.
  thm-grep-barren-prune $p |- ( q0 -> ( rec ( nj , ne ) =n 0n ) ) $=
    f-q0 f-nm f-nw syn-rec syn-n0 syn-neqw f-nj f-ne syn-rec syn-n0
    syn-neqw thm-grep-barren-prune.3 f-q0 f-nj f-ne syn-rec f-nm f-nw
    syn-rec syn-neqw f-nm f-nw syn-rec syn-n0 syn-neqw f-nj f-ne syn-rec
    syn-n0 syn-neqw syn-wi f-q0 f-nm f-nw syn-rec f-nj f-ne syn-rec
    syn-neqw f-nj f-ne syn-rec f-nm f-nw syn-rec syn-neqw f-q0 f-nw f-ne
    syn-neqw f-nm f-nw syn-rec f-nj f-ne syn-rec syn-neqw
    thm-grep-barren-prune.2 f-q0 f-nm f-nj syn-neqw f-nw f-ne syn-neqw
    f-nm f-nw syn-rec f-nj f-ne syn-rec syn-neqw syn-wi
    thm-grep-barren-prune.1 f-nm f-nw f-nj f-ne ax-neq-rec-cong lem-syl
    lem-mpd f-nm f-nw syn-rec f-nj f-ne syn-rec ax-neq-sym lem-syl f-nj
    f-ne syn-rec f-nm f-nw syn-rec syn-n0 ax-neq-trans lem-syl lem-mpd $.
$}

$( P18c induction step: if the outputs agree before an entry they agree after it, in the $)
$( same order. Guards: both walks take entries in one order; a visited entry appends the $)
$( same matches; a pruned one appends none here and none uncached (P18b).   $)
${
  thm-grep-walk-step.1   $e |- ( nm =n ne ) $.
  thm-grep-walk-step.2   $e |- ( ~ q0 -> ( nj =n nw ) ) $.
  thm-grep-walk-step.3   $e |- ( q0 -> ( nj =n 0n ) ) $.
  thm-grep-walk-step.4   $e |- ( q0 -> ( nw =n 0n ) ) $.
  thm-grep-walk-step $p |- ( rec ( nm , nj ) =n rec ( ne , nw ) ) $=
    f-nj f-nw syn-neqw f-nm f-nj syn-rec f-ne f-nw syn-rec syn-neqw f-q0
    f-nj f-nw syn-neqw f-q0 syn-n0 f-nw syn-neqw f-nj f-nw syn-neqw f-q0
    f-nw syn-n0 syn-neqw syn-n0 f-nw syn-neqw thm-grep-walk-step.4 f-nw
    syn-n0 ax-neq-sym lem-syl f-q0 f-nj syn-n0 syn-neqw syn-n0 f-nw
    syn-neqw f-nj f-nw syn-neqw syn-wi thm-grep-walk-step.3 f-nj syn-n0
    f-nw ax-neq-trans lem-syl lem-mpd thm-grep-walk-step.2 lem-cases f-nm
    f-ne syn-neqw f-nj f-nw syn-neqw f-nm f-nj syn-rec f-ne f-nw syn-rec
    syn-neqw syn-wi thm-grep-walk-step.1 f-nm f-nj f-ne f-nw
    ax-neq-rec-cong ax-mp ax-mp $.
$}

$( P18d induction step: work stays <= positions * |program|. Guard: the `seen` generation $)
$( mark admits each instruction at most once per position (nd <= nw).       $)
${
  thm-grep-nfa-work-step.1 $e |- ~ ( nj lt na ) $.
  thm-grep-nfa-work-step.2 $e |- ~ ( nw lt nd ) $.
  thm-grep-nfa-work-step.3 $e |- ( nn =n ( nj plus nw ) ) $.
  thm-grep-nfa-work-step $p |- ~ ( nn lt ( na plus nd ) ) $=
    f-nj f-nw syn-nplus f-na f-nd syn-nplus syn-wlt syn-wn f-nn f-na f-nd
    syn-nplus syn-wlt syn-wn f-nw f-nd syn-wlt syn-wn f-nj f-nw syn-nplus
    f-na f-nd syn-nplus syn-wlt syn-wn thm-grep-nfa-work-step.2 f-nj f-na
    syn-wlt syn-wn f-nw f-nd syn-wlt syn-wn f-nj f-nw syn-nplus f-na f-nd
    syn-nplus syn-wlt syn-wn syn-wi thm-grep-nfa-work-step.1 f-na f-nd
    f-nj f-nw ax-nplus-mono ax-mp ax-mp f-nn f-na f-nd syn-nplus syn-wlt
    f-nj f-nw syn-nplus f-na f-nd syn-nplus syn-wlt f-nn f-nj f-nw
    syn-nplus syn-neqw f-nn f-na f-nd syn-nplus syn-wlt f-nj f-nw
    syn-nplus f-na f-nd syn-nplus syn-wlt syn-wi thm-grep-nfa-work-step.3
    f-nn f-nj f-nw syn-nplus f-na f-nd syn-nplus ax-lt-cong-l ax-mp
    lem-con3 ax-mp $.
$}

$( --- 21. P19: Delta-Base Segment Pinning Under Compaction ---             $)
$( P19a induction step along a delta chain: if the base reads the same after compaction and $)
$( the delta record was copied verbatim, the object is reconstructed unchanged. $)
${
  thm-pin-delta-step.1   $e |- ( ne =n nm ) $.
  thm-pin-delta-step.2   $e |- ( nd =n na ) $.
  thm-pin-delta-step.3   $e |- ( nh =n rec ( nm , na ) ) $.
  thm-pin-delta-step $p |- ( rec ( ne , nd ) =n nh ) $=
    f-nm f-na syn-rec f-nh syn-neqw f-ne f-nd syn-rec f-nh syn-neqw f-nh
    f-nm f-na syn-rec syn-neqw f-nm f-na syn-rec f-nh syn-neqw
    thm-pin-delta-step.3 f-nh f-nm f-na syn-rec ax-neq-sym ax-mp f-ne f-nd
    syn-rec f-nm f-na syn-rec syn-neqw f-nm f-na syn-rec f-nh syn-neqw
    f-ne f-nd syn-rec f-nh syn-neqw syn-wi f-nd f-na syn-neqw f-ne f-nd
    syn-rec f-nm f-na syn-rec syn-neqw thm-pin-delta-step.2 f-ne f-nm
    syn-neqw f-nd f-na syn-neqw f-ne f-nd syn-rec f-nm f-na syn-rec
    syn-neqw syn-wi thm-pin-delta-step.1 f-ne f-nd f-nm f-na
    ax-neq-rec-cong ax-mp ax-mp f-ne f-nd syn-rec f-nm f-na syn-rec f-nh
    ax-neq-trans ax-mp ax-mp $.
$}

$( P19b: the recorded set stays closed over ancestor segments across a compaction step. $)
$( Guard `moved -> recorded(destination)` is NOT in the engine: `compactSparseSegments` does $)
$( not add it (docs/FORMAL_WAVE5_6_PROOFS.md, finding 1).                   $)
${
  thm-pin-move-closed.1  $e |- ( q0 -> q1 ) $.
  thm-pin-move-closed.2  $e |- ( q2 -> q3 ) $.
  thm-pin-move-closed.3  $e |- ( ~ q2 -> ( q1 -> q3 ) ) $.
  thm-pin-move-closed $p |- ( q0 -> q3 ) $=
    f-q2 f-q0 f-q3 syn-wi f-q2 f-q3 f-q0 f-q3 syn-wi thm-pin-move-closed.2
    f-q3 f-q0 ax-1 lem-syl f-q2 syn-wn f-q2 syn-wn f-q0 syn-wa f-q3 f-q0
    f-q2 syn-wn f-q0 ax-and-pr f-q2 syn-wn f-q0 syn-wa f-q3 syn-wi f-q2
    syn-wn f-q2 syn-wn f-q0 syn-wa f-q3 syn-wi syn-wi f-q2 syn-wn f-q0
    syn-wa f-q1 f-q3 f-q2 syn-wn f-q0 syn-wa f-q0 f-q1 f-q2 syn-wn f-q0
    syn-wa f-q2 syn-wn f-q0 syn-wa f-q0 f-q2 syn-wn f-q0 syn-wa lem-id
    f-q2 syn-wn f-q0 ax-and-er lem-syl thm-pin-move-closed.1 lem-syl f-q2
    syn-wn f-q0 syn-wa f-q2 syn-wn f-q1 f-q3 syn-wi f-q2 syn-wn f-q0
    syn-wa f-q2 syn-wn f-q0 syn-wa f-q2 syn-wn f-q2 syn-wn f-q0 syn-wa
    lem-id f-q2 syn-wn f-q0 ax-and-el lem-syl thm-pin-move-closed.3
    lem-syl lem-mpd f-q2 syn-wn f-q0 syn-wa f-q3 syn-wi f-q2 syn-wn ax-1
    ax-mp lem-syld lem-cases $.
$}

$( P19c: replay can read every ancestor of an omitted live or tombstoned record. Guards: $)
$( the segment is recorded; a recorded segment is unlinked only after a durable snapshot $)
$( that supersedes its location.                                            $)
${
  thm-pin-replay-readable.1 $e |- ( q0 -> q1 ) $.
  thm-pin-replay-readable.2 $e |- ( q1 -> ( q2 -> q3 ) ) $.
  thm-pin-replay-readable.3 $e |- ( ~ q2 -> q4 ) $.
  thm-pin-replay-readable.4 $e |- ( q3 -> q4 ) $.
  thm-pin-replay-readable $p |- ( q0 -> q4 ) $=
    f-q2 f-q0 f-q4 syn-wi f-q0 f-q2 f-q4 f-q0 f-q0 f-q2 syn-wa f-q4 f-q2
    f-q0 f-q2 ax-and-pr f-q0 f-q2 syn-wa f-q4 syn-wi f-q0 f-q0 f-q2 syn-wa
    f-q4 syn-wi syn-wi f-q0 f-q2 syn-wa f-q3 f-q4 f-q0 f-q2 syn-wa f-q2
    f-q3 f-q0 f-q2 syn-wa f-q0 f-q2 syn-wa f-q2 f-q0 f-q2 syn-wa lem-id
    f-q0 f-q2 ax-and-er lem-syl f-q0 f-q2 syn-wa f-q0 f-q2 f-q3 syn-wi
    f-q0 f-q2 syn-wa f-q0 f-q2 syn-wa f-q0 f-q0 f-q2 syn-wa lem-id f-q0
    f-q2 ax-and-el lem-syl f-q0 f-q1 f-q2 f-q3 syn-wi
    thm-pin-replay-readable.1 thm-pin-replay-readable.2 lem-syl lem-syl
    lem-mpd thm-pin-replay-readable.4 lem-syl f-q0 f-q2 syn-wa f-q4 syn-wi
    f-q0 ax-1 ax-mp lem-syld lem-com12 f-q2 syn-wn f-q2 syn-wn f-q0 syn-wa
    f-q4 f-q0 f-q2 syn-wn f-q0 ax-and-pr f-q2 syn-wn f-q0 syn-wa f-q4
    syn-wi f-q2 syn-wn f-q2 syn-wn f-q0 syn-wa f-q4 syn-wi syn-wi f-q2
    syn-wn f-q0 syn-wa f-q2 syn-wn f-q4 f-q2 syn-wn f-q0 syn-wa f-q2
    syn-wn f-q0 syn-wa f-q2 syn-wn f-q2 syn-wn f-q0 syn-wa lem-id f-q2
    syn-wn f-q0 ax-and-el lem-syl thm-pin-replay-readable.3 lem-syl f-q2
    syn-wn f-q0 syn-wa f-q4 syn-wi f-q2 syn-wn ax-1 ax-mp lem-syld
    lem-cases $.
$}

$( --- 22. P20: Path-Spine Log Filtering and Horizon-Floor Blame ---        $)
$( P20a: equal subtree ids on the spine give equal entries at the path, so the walk may stop $)
$( there. Sibling subtrees occur in no hypothesis: they are not read.       $)
${
  thm-spine-subtree-equal.1 $e |- ( nm =n ne ) $.
  thm-spine-subtree-equal.2 $e |- ( na =n rec ( nm , nw ) ) $.
  thm-spine-subtree-equal.3 $e |- ( nd =n rec ( ne , nw ) ) $.
  thm-spine-subtree-equal $p |- ( na =n nd ) $=
    f-ne f-nw syn-rec f-nd syn-neqw f-na f-nd syn-neqw f-nd f-ne f-nw
    syn-rec syn-neqw f-ne f-nw syn-rec f-nd syn-neqw
    thm-spine-subtree-equal.3 f-nd f-ne f-nw syn-rec ax-neq-sym ax-mp f-na
    f-ne f-nw syn-rec syn-neqw f-ne f-nw syn-rec f-nd syn-neqw f-na f-nd
    syn-neqw syn-wi f-nm f-nw syn-rec f-ne f-nw syn-rec syn-neqw f-na f-ne
    f-nw syn-rec syn-neqw f-nw f-nw syn-neqw f-nm f-nw syn-rec f-ne f-nw
    syn-rec syn-neqw f-nw ax-neq-refl f-nm f-ne syn-neqw f-nw f-nw
    syn-neqw f-nm f-nw syn-rec f-ne f-nw syn-rec syn-neqw syn-wi
    thm-spine-subtree-equal.1 f-nm f-nw f-ne f-nw ax-neq-rec-cong ax-mp
    ax-mp f-na f-nm f-nw syn-rec syn-neqw f-nm f-nw syn-rec f-ne f-nw
    syn-rec syn-neqw f-na f-ne f-nw syn-rec syn-neqw syn-wi
    thm-spine-subtree-equal.2 f-na f-nm f-nw syn-rec f-ne f-nw syn-rec
    ax-neq-trans ax-mp ax-mp f-na f-ne f-nw syn-rec f-nd ax-neq-trans
    ax-mp ax-mp $.
$}

$( P20b: a commit is listed iff the path's (mode, id), absent included, differs from its $)
$( first parent's in the fully expanded trees. Guard: the spine lookup equals that lookup. $)
${
  thm-spine-modifies-iff.1 $e |- ( na =n nm ) $.
  thm-spine-modifies-iff.2 $e |- ( nd =n ne ) $.
  thm-spine-modifies-iff.3 $e |- ( q0 -> ~ ( na =n nd ) ) $.
  thm-spine-modifies-iff.4 $e |- ( ~ ( na =n nd ) -> q0 ) $.
  thm-spine-modifies-iff $p |- ( ( q0 -> ~ ( nm =n ne ) ) /\ ( ~ ( nm =n ne ) -> q0 ) ) $=
    f-nm f-ne syn-neqw syn-wn f-q0 syn-wi f-q0 f-nm f-ne syn-neqw syn-wn
    syn-wi f-nm f-ne syn-neqw syn-wn f-q0 syn-wi syn-wa f-nm f-ne syn-neqw
    syn-wn f-na f-nd syn-neqw syn-wn f-q0 f-na f-nd syn-neqw f-nm f-ne
    syn-neqw f-na f-nd syn-neqw f-nd f-ne syn-neqw f-nm f-ne syn-neqw f-nd
    f-ne syn-neqw f-na f-nd syn-neqw f-nd f-ne syn-neqw syn-wi
    thm-spine-modifies-iff.2 f-nd f-ne syn-neqw f-na f-nd syn-neqw ax-1
    ax-mp f-na f-nd syn-neqw f-nm f-nd syn-neqw f-nd f-ne syn-neqw f-nm
    f-ne syn-neqw syn-wi f-na f-nd syn-neqw f-na f-nd syn-neqw f-nm f-nd
    syn-neqw f-na f-nd syn-neqw lem-id f-na f-nd syn-neqw f-nm f-na
    syn-neqw f-na f-nd syn-neqw f-nm f-nd syn-neqw syn-wi f-nm f-na
    syn-neqw f-na f-nd syn-neqw f-nm f-na syn-neqw syn-wi f-na f-nm
    syn-neqw f-nm f-na syn-neqw thm-spine-modifies-iff.1 f-na f-nm
    ax-neq-sym ax-mp f-nm f-na syn-neqw f-na f-nd syn-neqw ax-1 ax-mp f-nm
    f-na f-nd ax-neq-trans lem-syl lem-mpd f-nm f-nd f-ne ax-neq-trans
    lem-syl lem-mpd lem-con3 thm-spine-modifies-iff.4 lem-syl f-q0 f-nm
    f-ne syn-neqw syn-wn syn-wi f-nm f-ne syn-neqw syn-wn f-q0 syn-wi f-q0
    f-nm f-ne syn-neqw syn-wn syn-wi f-nm f-ne syn-neqw syn-wn f-q0 syn-wi
    syn-wa syn-wi f-q0 f-na f-nd syn-neqw syn-wn f-nm f-ne syn-neqw syn-wn
    thm-spine-modifies-iff.3 f-nm f-ne syn-neqw f-na f-nd syn-neqw f-nm
    f-ne syn-neqw f-ne f-nd syn-neqw f-na f-nd syn-neqw f-ne f-nd syn-neqw
    f-nm f-ne syn-neqw f-ne f-nd syn-neqw syn-wi f-nd f-ne syn-neqw f-ne
    f-nd syn-neqw thm-spine-modifies-iff.2 f-nd f-ne ax-neq-sym ax-mp f-ne
    f-nd syn-neqw f-nm f-ne syn-neqw ax-1 ax-mp f-nm f-ne syn-neqw f-na
    f-ne syn-neqw f-ne f-nd syn-neqw f-na f-nd syn-neqw syn-wi f-nm f-ne
    syn-neqw f-nm f-ne syn-neqw f-na f-ne syn-neqw f-nm f-ne syn-neqw
    lem-id f-nm f-ne syn-neqw f-na f-nm syn-neqw f-nm f-ne syn-neqw f-na
    f-ne syn-neqw syn-wi f-na f-nm syn-neqw f-nm f-ne syn-neqw f-na f-nm
    syn-neqw syn-wi thm-spine-modifies-iff.1 f-na f-nm syn-neqw f-nm f-ne
    syn-neqw ax-1 ax-mp f-na f-nm f-ne ax-neq-trans lem-syl lem-mpd f-na
    f-ne f-nd ax-neq-trans lem-syl lem-mpd lem-con3 lem-syl f-q0 f-nm f-ne
    syn-neqw syn-wn syn-wi f-nm f-ne syn-neqw syn-wn f-q0 syn-wi ax-and-pr
    ax-mp ax-mp $.
$}

$( P20c: each first-parent step strictly lowers the height, staying below the start bound, $)
$( and no step leaves a root or a horizon floor. Guard: commit graphs are acyclic. $)
${
  thm-spine-walk-descends.1 $e |- ( nn lt nh ) $.
  thm-spine-walk-descends.2 $e |- ( q0 -> ( nm lt nn ) ) $.
  thm-spine-walk-descends.3 $e |- ( q0 -> ~ q1 ) $.
  thm-spine-walk-descends.4 $e |- ( q0 -> q2 ) $.
  thm-spine-walk-descends.5 $e |- ( q3 -> ~ q2 ) $.
  thm-spine-walk-descends $p |- ( ( q0 -> ( nm lt nh ) ) /\ ( ( q1 \/ q3 ) -> ~ q0 ) ) $=
    f-q1 f-q3 syn-wo f-q0 syn-wn syn-wi f-q0 f-nm f-nh syn-wlt syn-wi f-q1
    f-q3 syn-wo f-q0 syn-wn syn-wi syn-wa f-q1 f-q3 f-q0 syn-wn f-q0 f-q1
    syn-wn syn-wi f-q1 f-q0 syn-wn syn-wi thm-spine-walk-descends.3 f-q0
    f-q1 lem-con2t ax-mp f-q3 f-q2 syn-wn f-q0 syn-wn
    thm-spine-walk-descends.5 f-q0 f-q2 thm-spine-walk-descends.4 lem-con3
    lem-syl lem-jao f-q0 f-nm f-nh syn-wlt syn-wi f-q1 f-q3 syn-wo f-q0
    syn-wn syn-wi f-q0 f-nm f-nh syn-wlt syn-wi f-q1 f-q3 syn-wo f-q0
    syn-wn syn-wi syn-wa syn-wi f-q0 f-nn f-nh syn-wlt f-nm f-nh syn-wlt
    f-nn f-nh syn-wlt f-q0 f-nn f-nh syn-wlt syn-wi
    thm-spine-walk-descends.1 f-nn f-nh syn-wlt f-q0 ax-1 ax-mp f-q0 f-nm
    f-nn syn-wlt f-nn f-nh syn-wlt f-nm f-nh syn-wlt syn-wi
    thm-spine-walk-descends.2 f-nm f-nn f-nh ax-lt-trans lem-syl lem-mpd
    f-q0 f-nm f-nh syn-wlt syn-wi f-q1 f-q3 syn-wo f-q0 syn-wn syn-wi
    ax-and-pr ax-mp ax-mp $.
$}

$( P20d induction step: a line passed to the parent is byte-equal to the blamed line. $)
$( Guard: the line diff maps only equal lines.                              $)
${
  thm-blame-line-carried.1 $e |- ( nj =n nh ) $.
  thm-blame-line-carried.2 $e |- ( q0 -> ( nw =n nj ) ) $.
  thm-blame-line-carried $p |- ( q0 -> ( nw =n nh ) ) $=
    f-q0 f-nj f-nh syn-neqw f-nw f-nh syn-neqw f-nj f-nh syn-neqw f-q0
    f-nj f-nh syn-neqw syn-wi thm-blame-line-carried.1 f-nj f-nh syn-neqw
    f-q0 ax-1 ax-mp f-q0 f-nw f-nj syn-neqw f-nj f-nh syn-neqw f-nw f-nh
    syn-neqw syn-wi thm-blame-line-carried.2 f-nw f-nj f-nh ax-neq-trans
    lem-syl lem-mpd $.
$}

$( P20e: at a root or horizon floor the line is attributed to that commit, and a floor is $)
$( marked `boundary` (attribution is a bound, not the introducing commit).  $)
${
  thm-blame-floor-attributes.1 $e |- ( q0 -> q2 ) $.
  thm-blame-floor-attributes.2 $e |- ( q1 -> ~ q0 ) $.
  thm-blame-floor-attributes.3 $e |- ( q3 -> ~ q2 ) $.
  thm-blame-floor-attributes.4 $e |- ( ~ q0 -> q4 ) $.
  thm-blame-floor-attributes.5 $e |- ( q3 -> q5 ) $.
  thm-blame-floor-attributes $p |- ( ( ( q1 \/ q3 ) -> q4 ) /\ ( q3 -> q5 ) ) $=
    f-q3 f-q5 syn-wi f-q1 f-q3 syn-wo f-q4 syn-wi f-q3 f-q5 syn-wi syn-wa
    thm-blame-floor-attributes.5 f-q1 f-q3 syn-wo f-q4 syn-wi f-q3 f-q5
    syn-wi f-q1 f-q3 syn-wo f-q4 syn-wi f-q3 f-q5 syn-wi syn-wa syn-wi
    f-q1 f-q3 syn-wo f-q0 syn-wn f-q4 f-q1 f-q3 f-q0 syn-wn
    thm-blame-floor-attributes.2 f-q3 f-q2 syn-wn f-q0 syn-wn
    thm-blame-floor-attributes.3 f-q0 f-q2 thm-blame-floor-attributes.1
    lem-con3 lem-syl lem-jao thm-blame-floor-attributes.4 lem-syl f-q1
    f-q3 syn-wo f-q4 syn-wi f-q3 f-q5 syn-wi ax-and-pr ax-mp ax-mp $.
$}

